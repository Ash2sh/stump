//! FictionBook 2.0 (`.fb2` and `.fb2.zip`) media processor and XHTML publication builder.
//!
//! Keeps source `.fb2` / `.fb2.zip` files unmodified on disk while exposing metadata,
//! covers, chapterized XHTML5 / EPUB 3 XHTML spine items, shared CSS, embedded image
//! resources, and table of contents to both `MediaProcessor` and Stump's Readium Web
//! Publication pipeline.

mod parser;
mod xhtml;

use std::{
	collections::{HashMap, VecDeque},
	path::{Path, PathBuf},
	sync::{Arc, Condvar, LazyLock, Mutex},
	time::{Duration, Instant, SystemTime},
};

use crate::{
	fs_utils::{
		ContentType,
		hash::{self, HASH_SAMPLE_COUNT, HASH_SAMPLE_SIZE, generate_koreader_hash},
	},
	media::processor::{
		AnalyzedPage, GeneratedFileHashes, MediaProcessor, MediaProcessorOptions,
		ProcessedMediaFile, epub::normalize_resource_path, error::MediaProcessorError,
	},
	metadata::ProcessedMediaMetadata,
};

pub use parser::{
	Fb2Metadata, MAX_FB2_BYTES, validate_fb2_bytes, validate_fb2_zip_reader,
};
pub use xhtml::{
	FB2_BASE_CSS, FB2_STYLESHEET_PATH, FB2_UNCOMPRESSED_PAGE_BYTES, Fb2Chapter,
	Fb2Publication, Fb2Resource, Fb2TocEntry,
};

const FB2_CACHE_MAX_ENTRIES: usize = 4;
const FB2_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;
const FB2_CACHE_TTL: Duration = Duration::from_secs(300);

#[derive(Clone, PartialEq, Eq, Hash)]
struct CacheKey {
	path: PathBuf,
	modified: Option<SystemTime>,
	len: u64,
}

struct CachedFb2 {
	key: CacheKey,
	publication: Arc<Fb2Publication>,
	approx_bytes: usize,
	inserted_at: Instant,
}

struct Fb2CacheState {
	entries: VecDeque<CachedFb2>,
	total_bytes: usize,
	in_flight: HashMap<CacheKey, Arc<(Mutex<bool>, Condvar)>>,
}

impl Fb2CacheState {
	fn new() -> Self {
		Self {
			entries: VecDeque::with_capacity(FB2_CACHE_MAX_ENTRIES),
			total_bytes: 0,
			in_flight: HashMap::new(),
		}
	}
}

static FB2_CACHE: LazyLock<Mutex<Fb2CacheState>> =
	LazyLock::new(|| Mutex::new(Fb2CacheState::new()));

struct InFlightGuard {
	key: CacheKey,
	signal: Arc<(Mutex<bool>, Condvar)>,
}

impl Drop for InFlightGuard {
	fn drop(&mut self) {
		{
			let mut state = FB2_CACHE
				.lock()
				.unwrap_or_else(|poisoned| poisoned.into_inner());
			state.in_flight.remove(&self.key);
		}
		let (lock, cvar) = &*self.signal;
		let mut done = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
		*done = true;
		cvar.notify_all();
	}
}

fn map_fs_error(err: std::io::Error) -> MediaProcessorError {
	if err.kind() == std::io::ErrorKind::NotFound {
		MediaProcessorError::FileNotFound
	} else {
		MediaProcessorError::Io(err)
	}
}

fn make_cache_key(path: &Path) -> Result<CacheKey, MediaProcessorError> {
	let meta = std::fs::metadata(path).map_err(map_fs_error)?;
	Ok(CacheKey {
		path: path.to_path_buf(),
		modified: meta.modified().ok(),
		len: meta.len(),
	})
}

fn prune_expired(state: &mut Fb2CacheState, now: Instant) {
	let mut retained = VecDeque::with_capacity(state.entries.len());
	let mut total = 0usize;
	while let Some(entry) = state.entries.pop_front() {
		if now.saturating_duration_since(entry.inserted_at) < FB2_CACHE_TTL {
			total = total.saturating_add(entry.approx_bytes);
			retained.push_back(entry);
		}
	}
	state.entries = retained;
	state.total_bytes = total;
}

fn lookup_cached(key: &CacheKey) -> Option<Arc<Fb2Publication>> {
	let mut state = FB2_CACHE
		.lock()
		.unwrap_or_else(|poisoned| poisoned.into_inner());
	prune_expired(&mut state, Instant::now());
	let pos = state.entries.iter().position(|entry| &entry.key == key)?;
	let entry = state.entries.remove(pos)?;
	let pub_arc = Arc::clone(&entry.publication);
	state.entries.push_front(entry);
	Some(pub_arc)
}

fn insert_cached(key: CacheKey, publication: &Arc<Fb2Publication>) {
	let approx_bytes = publication.estimated_bytes();
	if approx_bytes > FB2_CACHE_MAX_BYTES {
		return;
	}

	let mut state = FB2_CACHE
		.lock()
		.unwrap_or_else(|poisoned| poisoned.into_inner());
	let now = Instant::now();
	prune_expired(&mut state, now);

	// Remove any stale entries for the same file path before inserting.
	let mut i = 0;
	while i < state.entries.len() {
		if state.entries[i].key.path == key.path {
			if let Some(removed) = state.entries.remove(i) {
				state.total_bytes =
					state.total_bytes.saturating_sub(removed.approx_bytes);
			}
		} else {
			i += 1;
		}
	}

	while state.entries.len() >= FB2_CACHE_MAX_ENTRIES
		|| state.total_bytes.saturating_add(approx_bytes) > FB2_CACHE_MAX_BYTES
	{
		let Some(evicted) = state.entries.pop_back() else {
			break;
		};
		state.total_bytes = state.total_bytes.saturating_sub(evicted.approx_bytes);
	}

	state.total_bytes = state.total_bytes.saturating_add(approx_bytes);
	state.entries.push_front(CachedFb2 {
		key,
		publication: Arc::clone(publication),
		approx_bytes,
		inserted_at: now,
	});
}

/// A file processor for `.fb2` and `.fb2.zip` FictionBook files.
pub struct Fb2Processor;

/// Load and parse an `.fb2` or `.fb2.zip` book into a bounded, singleflight-cached `Fb2Publication`.
pub fn load_fb2_publication(
	path: &Path,
) -> Result<Arc<Fb2Publication>, MediaProcessorError> {
	let key = make_cache_key(path)?;

	let signal = loop {
		let mut state = FB2_CACHE
			.lock()
			.unwrap_or_else(|poisoned| poisoned.into_inner());
		prune_expired(&mut state, Instant::now());

		if let Some(pos) = state.entries.iter().position(|entry| entry.key == key) {
			if let Some(entry) = state.entries.remove(pos) {
				let pub_arc = Arc::clone(&entry.publication);
				state.entries.push_front(entry);
				return Ok(pub_arc);
			}
		}

		if let Some(existing) = state.in_flight.get(&key).cloned() {
			drop(state);
			let (lock, cvar) = &*existing;
			let mut done = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
			while !*done {
				done = cvar
					.wait(done)
					.unwrap_or_else(|poisoned| poisoned.into_inner());
			}
			continue;
		}

		let notify = Arc::new((Mutex::new(false), Condvar::new()));
		state.in_flight.insert(key.clone(), Arc::clone(&notify));
		break notify;
	};

	let _guard = InFlightGuard {
		key: key.clone(),
		signal,
	};

	let parsed = parser::parse_fb2_file(path, true)?;
	let publication = Arc::new(xhtml::build_fb2_publication(parsed));
	insert_cached(key, &publication);

	Ok(publication)
}

/// Extract the cover image from an `.fb2` or `.fb2.zip` file.
pub fn get_cover(path: &Path) -> Result<(ContentType, Vec<u8>), MediaProcessorError> {
	let key = make_cache_key(path)?;
	if let Some(pub_doc) = lookup_cached(&key) {
		let cover_path = pub_doc
			.cover_resource_path
			.as_deref()
			.ok_or(MediaProcessorError::CoverNotFound)?;
		let resource = pub_doc
			.resources
			.get(cover_path)
			.ok_or(MediaProcessorError::CoverNotFound)?;
		return Ok((resource.content_type, resource.data.clone()));
	}

	parser::parse_fb2_cover(path)
}

/// Retrieve a virtual chapter XHTML, shared stylesheet, or embedded image resource by package-relative path.
pub fn get_resource_by_path(
	path: &Path,
	resource_path: &Path,
) -> Result<(ContentType, Vec<u8>), MediaProcessorError> {
	let normalized = normalize_resource_path(resource_path.to_path_buf(), "");
	if normalized.components().any(|c| {
		matches!(
			c,
			std::path::Component::ParentDir
				| std::path::Component::RootDir
				| std::path::Component::Prefix(_)
		)
	}) {
		return Err(MediaProcessorError::ResourceNotFound(
			resource_path.display().to_string(),
		));
	}
	let key = normalized.to_string_lossy().replace('\\', "/");

	if key == FB2_STYLESHEET_PATH {
		let _ = std::fs::metadata(path).map_err(map_fs_error)?;
		return Ok((ContentType::CSS, FB2_BASE_CSS.as_bytes().to_vec()));
	}

	let pub_doc = load_fb2_publication(path)?;

	if let Some(chapter) = pub_doc.chapters.iter().find(|ch| ch.package_path == key) {
		return Ok((ContentType::XHTML, chapter.xhtml.as_bytes().to_vec()));
	}

	if let Some(resource) = pub_doc.resources.get(&key) {
		return Ok((resource.content_type, resource.data.clone()));
	}

	Err(MediaProcessorError::ResourceNotFound(key))
}

impl MediaProcessor for Fb2Processor {
	fn generate_stump_hash(&self, path: &Path) -> Result<String, MediaProcessorError> {
		let file_len = std::fs::metadata(path).map_err(map_fs_error)?.len();
		let threshold = HASH_SAMPLE_SIZE * HASH_SAMPLE_COUNT;

		let sample_size = if file_len > threshold {
			if file_len / threshold > 4 {
				threshold
			} else {
				file_len / 2
			}
		} else {
			file_len
		};

		Ok(hash::generate(path, sample_size)?)
	}

	fn generate_hashes(
		&self,
		path: &Path,
		MediaProcessorOptions {
			generate_file_hashes,
			generate_koreader_hashes,
			..
		}: MediaProcessorOptions,
	) -> Result<GeneratedFileHashes, MediaProcessorError> {
		let stump_hash = generate_file_hashes
			.then(|| self.generate_stump_hash(path))
			.transpose()?;
		let koreader_hash = generate_koreader_hashes
			.then(|| generate_koreader_hash(path))
			.transpose()?;

		Ok(GeneratedFileHashes {
			stump: stump_hash,
			koreader: koreader_hash,
		})
	}

	fn process_metadata(
		&self,
		path: &Path,
	) -> Result<Option<ProcessedMediaMetadata>, MediaProcessorError> {
		let key = make_cache_key(path)?;
		if let Some(pub_doc) = lookup_cached(&key) {
			return Ok(Some(ProcessedMediaMetadata::from(&pub_doc.metadata)));
		}

		let meta = parser::parse_fb2_metadata(path)?;
		Ok(Some(ProcessedMediaMetadata::from(&meta)))
	}

	fn process(
		&self,
		path: &Path,
		options: MediaProcessorOptions,
	) -> Result<ProcessedMediaFile, MediaProcessorError> {
		let key = make_cache_key(path)?;
		let (metadata, pages) = if let Some(pub_doc) = lookup_cached(&key) {
			let metadata = options
				.process_metadata
				.then(|| ProcessedMediaMetadata::from(&pub_doc.metadata));
			(metadata, pub_doc.synthetic_pages)
		} else {
			let parsed = parser::parse_fb2_file(path, false)?;
			let pub_doc = xhtml::build_fb2_publication(parsed);
			let metadata = options
				.process_metadata
				.then(|| ProcessedMediaMetadata::from(&pub_doc.metadata));
			(metadata, pub_doc.synthetic_pages)
		};

		let hashes = self.generate_hashes(path, options)?;

		Ok(ProcessedMediaFile {
			path: path.to_path_buf(),
			hash: hashes.stump,
			koreader_hash: hashes.koreader,
			metadata,
			pages,
		})
	}

	fn get_page(
		&self,
		path: &Path,
		page: i32,
	) -> Result<(ContentType, Vec<u8>), MediaProcessorError> {
		if page == 1 {
			return get_cover(path);
		}
		if page < 1 {
			return Err(MediaProcessorError::PageNotFound);
		}

		let pub_doc = load_fb2_publication(path)?;
		let idx = (page - 2) as usize;
		let chapter = pub_doc
			.chapters
			.get(idx)
			.ok_or(MediaProcessorError::PageNotFound)?;

		Ok((ContentType::XHTML, chapter.xhtml.as_bytes().to_vec()))
	}

	fn get_page_count(&self, path: &Path) -> Result<i32, MediaProcessorError> {
		let key = make_cache_key(path)?;
		if let Some(pub_doc) = lookup_cached(&key) {
			return Ok(pub_doc.synthetic_pages);
		}

		let parsed = parser::parse_fb2_file(path, false)?;
		let pub_doc = xhtml::build_fb2_publication(parsed);
		Ok(pub_doc.synthetic_pages)
	}

	fn get_page_content_types(
		&self,
		path: &Path,
		pages: Vec<i32>,
	) -> Result<HashMap<i32, ContentType>, MediaProcessorError> {
		let pub_doc = load_fb2_publication(path)?;
		let mut content_types = HashMap::with_capacity(pages.len());

		for page in pages {
			if page == 1 {
				let cover_ct = pub_doc
					.cover_resource_path
					.as_deref()
					.and_then(|cp| pub_doc.resources.get(cp))
					.map(|res| res.content_type)
					.ok_or(MediaProcessorError::CoverNotFound)?;
				content_types.insert(page, cover_ct);
				continue;
			}
			if page < 1 {
				return Err(MediaProcessorError::PageNotFound);
			}
			let idx = (page - 2) as usize;
			if pub_doc.chapters.get(idx).is_some() {
				content_types.insert(page, ContentType::XHTML);
			} else {
				return Err(MediaProcessorError::PageNotFound);
			}
		}

		Ok(content_types)
	}

	fn analyze_page(
		&self,
		_path: &Path,
		_page: i32,
	) -> Result<AnalyzedPage, MediaProcessorError> {
		Err(MediaProcessorError::UnsupportedFile(
			"FB2 page analysis is not supported".to_string(),
		))
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::io::Write;

	const SAMPLE_PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

	fn sample_utf8_fb2() -> String {
		format!(
			r##"<?xml version="1.0" encoding="utf-8"?>
<FictionBook xmlns="http://www.gribuser.ru/xml/fictionbook/2.0" xmlns:l="http://www.w3.org/1999/xlink">
  <description>
    <title-info>
      <genre>sf_fantasy</genre>
      <author><first-name>Ivan</first-name><last-name>Petrov</last-name></author>
      <book-title>Starlight &amp; Dust</book-title>
      <annotation><p>First paragraph.</p><p>Second paragraph.</p></annotation>
      <keywords>sci-fi, adventure</keywords>
      <date value="2024-03-15">2024</date>
      <coverpage><image l:href="#cover.png"/></coverpage>
      <lang>en</lang>
      <sequence name="Cosmos" number="2"/>
    </title-info>
    <publish-info>
      <publisher>Orbital Press</publisher>
      <isbn>978-0-00-000000-0</isbn>
    </publish-info>
    <document-info>
      <id>fb2-doc-123</id>
    </document-info>
  </description>
  <body>
    <section id="sec1">
      <title><p>Chapter One</p></title>
      <epigraph><p>To the stars.</p><text-author>Anon</text-author></epigraph>
      <p>Hello <emphasis>world <style name="x">nested</style></emphasis> with <strong>bold</strong> text<a l:href="#n1" type="note">[1]</a>.</p>
      <image l:href="#cover.png" alt="Scene"/>
      <section id="sec1-1">
        <title><p>Subsection A</p></title>
        <p>Nested paragraph &lt;escaped&gt;.</p>
      </section>
    </section>
  </body>
  <body name="notes">
    <section id="n1">
      <title><p>1</p></title>
      <p>Footnote explanation.</p>
    </section>
  </body>
  <binary id="cover.png" content-type="image/png">{SAMPLE_PNG_BASE64}</binary>
</FictionBook>"##
		)
	}

	#[test]
	fn test_parse_and_process_utf8_fb2() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("starlight.fb2");
		std::fs::write(&path, sample_utf8_fb2()).unwrap();

		let processor = Fb2Processor;
		let processed = processor
			.process(
				&path,
				MediaProcessorOptions {
					process_metadata: true,
					..Default::default()
				},
			)
			.unwrap();
		assert!(processed.pages >= 1);

		let meta = processed.metadata.unwrap();
		assert_eq!(meta.title.as_deref(), Some("Starlight & Dust"));
		assert_eq!(meta.writers, Some(vec!["Ivan Petrov".to_string()]));
		assert_eq!(meta.series.as_deref(), Some("Cosmos"));
		assert_eq!(meta.number, Some(2.0));
		assert_eq!(meta.publisher.as_deref(), Some("Orbital Press"));
		assert_eq!(meta.identifier_isbn.as_deref(), Some("978-0-00-000000-0"));
		assert_eq!(meta.identifier_uuid.as_deref(), Some("fb2-doc-123"));
		assert_eq!(meta.year, Some(2024));
		assert_eq!(meta.month, Some(3));
		assert_eq!(meta.day, Some(15));
		assert_eq!(
			meta.tags,
			Some(vec!["sci-fi".to_string(), "adventure".to_string()])
		);

		let (cover_ct, cover_bytes) = get_cover(&path).unwrap();
		assert_eq!(cover_ct, ContentType::PNG);
		assert!(!cover_bytes.is_empty());

		let pub_doc = load_fb2_publication(&path).unwrap();
		// Cover + Chapter One + Notes
		assert_eq!(pub_doc.chapters.len(), 3);
		assert_eq!(pub_doc.toc.len(), 2);
		assert_eq!(pub_doc.toc[0].label, "Chapter One");
		assert_eq!(pub_doc.toc[0].children.len(), 1);
		assert_eq!(pub_doc.toc[0].children[0].label, "Subsection A");

		let ch1_xhtml = &pub_doc.chapters[1].xhtml;
		assert!(
			ch1_xhtml.contains("Starlight &amp; Dust")
				|| ch1_xhtml.contains("Chapter One")
		);
		assert!(ch1_xhtml.contains("<em>world nested</em>"));
		assert!(ch1_xhtml.contains("<strong>bold</strong>"));
		assert!(ch1_xhtml.contains("href=\"notes.xhtml#n1\""));
		assert!(ch1_xhtml.contains("src=\"../images/cover.png\""));
		assert!(ch1_xhtml.contains("&lt;escaped&gt;"));

		let (res_ct, _) =
			get_resource_by_path(&path, Path::new("chapters/ch-0001.xhtml")).unwrap();
		assert_eq!(res_ct, ContentType::XHTML);
		let (css_ct, css_bytes) =
			get_resource_by_path(&path, Path::new(FB2_STYLESHEET_PATH)).unwrap();
		assert_eq!(css_ct, ContentType::CSS);
		assert!(!css_bytes.is_empty());
		let (img_ct, _) =
			get_resource_by_path(&path, Path::new("images/cover.png")).unwrap();
		assert_eq!(img_ct, ContentType::PNG);
		assert!(matches!(
			get_resource_by_path(&path, Path::new("missing/file.xhtml")),
			Err(MediaProcessorError::ResourceNotFound(_))
		));
	}

	#[test]
	fn test_windows_1251_fb2_zip() {
		let xml_utf8 = r#"<?xml version="1.0" encoding="windows-1251"?>
<FictionBook xmlns="http://www.gribuser.ru/xml/fictionbook/2.0">
  <description>
    <title-info>
      <author><first-name>Лев</first-name><last-name>Толстой</last-name></author>
      <book-title>Война и мир</book-title>
      <lang>ru</lang>
    </title-info>
  </description>
  <body>
    <section>
      <title><p>Глава первая</p></title>
      <p>Привет, мир!</p>
    </section>
  </body>
</FictionBook>"#;
		let (encoded, _, had_errors) = encoding_rs::WINDOWS_1251.encode(xml_utf8);
		assert!(!had_errors);

		let dir = tempfile::tempdir().unwrap();
		let zip_path = dir.path().join("war_and_peace.fb2.zip");
		{
			let f = std::fs::File::create(&zip_path).unwrap();
			let mut z = zip::ZipWriter::new(f);
			z.start_file("book.fb2", zip::write::FileOptions::<()>::default())
				.unwrap();
			z.write_all(&encoded).unwrap();
			z.finish().unwrap();
		}

		let f = std::fs::File::open(&zip_path).unwrap();
		validate_fb2_zip_reader(f).unwrap();

		let pub_doc = load_fb2_publication(&zip_path).unwrap();
		assert_eq!(pub_doc.metadata.title.as_deref(), Some("Война и мир"));
		assert_eq!(pub_doc.metadata.authors, vec!["Лев Толстой".to_string()]);
		assert!(pub_doc.chapters[0].xhtml.contains("Привет, мир!"));
	}

	#[test]
	fn test_rejects_non_fb2_and_spoofed_zip() {
		assert!(validate_fb2_bytes(b"<html><body>Not FB2</body></html>").is_err());
		assert!(validate_fb2_bytes(b"\x89PNG\r\n\x1a\n").is_err());

		let dir = tempfile::tempdir().unwrap();
		let bad_zip = dir.path().join("bad.fb2.zip");
		{
			let f = std::fs::File::create(&bad_zip).unwrap();
			let mut z = zip::ZipWriter::new(f);
			z.start_file("readme.txt", zip::write::FileOptions::<()>::default())
				.unwrap();
			z.write_all(b"hello").unwrap();
			z.finish().unwrap();
		}
		assert!(validate_fb2_zip_reader(std::fs::File::open(&bad_zip).unwrap()).is_err());
	}

	#[test]
	fn test_cyrillic_dates_and_html_entities_and_malformed_xml() {
		let fb2 = r#"<?xml version="1.0" encoding="utf-8"?>
<FictionBook xmlns="http://www.gribuser.ru/xml/fictionbook/2.0">
  <description><title-info>
    <book-title>Тест</book-title>
    <date>1 мая 2020</date>
    <lang>ru</lang>
  </title-info></description>
  <body>
    <section>
      <title><p>Глава</p></title>
      <p>&laquo;Привет&raquo; &mdash; мир &ndash; текст&hellip; конец&nbsp;строки.</p>
      <p><emphasis><strong>Пересечение</emphasis></strong></p>
    </section>
  </body>
</FictionBook>"#;
		let parsed = parser::parse_fb2_xml(fb2).unwrap();
		assert_eq!(parsed.metadata.year, Some(2020));
		let pub_doc = xhtml::build_fb2_publication(parsed);
		let html = &pub_doc.chapters[0].xhtml;
		assert!(html.contains("«Привет» — мир – текст… конец\u{00A0}строки."));
		assert!(html.contains("<em><strong>Пересечение</strong></em>"));

		// Verify other Cyrillic UTF-8 date edge cases do not panic.
		for date_str in ["20 век", "октябрь 1995"] {
			let xml = format!(
				r#"<FictionBook><description><title-info><date>{date_str}</date></title-info></description><body><section><p>Ok</p></section></body></FictionBook>"#
			);
			let _ = parser::parse_fb2_xml(&xml).unwrap();
		}
	}

	#[test]
	fn test_xss_and_css_injection_sanitized() {
		let fb2 = r#"<?xml version="1.0" encoding="utf-8"?>
<FictionBook xmlns="http://www.gribuser.ru/xml/fictionbook/2.0" xmlns:l="http://www.w3.org/1999/xlink">
  <description><title-info><book-title>Sec</book-title></title-info></description>
  <body>
    <section>
      <p><a l:href="javascript:alert(1)">evil</a> and <a l:href="data:text/html,boom">data</a> and <a l:href="https://example.com">safe</a></p>
      <table>
        <tr>
          <td align="left; background:url(https://evil)" colspan="bad" rowspan="0">badcell</td>
          <td align="CENTER" colspan="2" rowspan="3">goodcell</td>
        </tr>
      </table>
    </section>
  </body>
</FictionBook>"#;
		let pub_doc = xhtml::build_fb2_publication(parser::parse_fb2_xml(fb2).unwrap());
		let html = &pub_doc.chapters[0].xhtml;
		assert!(!html.contains("javascript:"));
		assert!(!html.contains("data:text/html"));
		assert!(!html.contains("background:url"));
		assert!(!html.contains("colspan=\"bad\""));
		assert!(!html.contains("rowspan=\"0\""));
		assert!(html.contains("evil and data"));
		assert!(html.contains("href=\"https://example.com\""));
		assert!(html.contains("style=\"text-align:center\""));
		assert!(html.contains("colspan=\"2\""));
		assert!(html.contains("rowspan=\"3\""));
		assert!(html.contains(">badcell<"));
		assert!(html.contains(">goodcell<"));
	}

	#[test]
	fn test_rejects_comment_spoofed_fb2_and_zip_bomb() {
		assert!(
			validate_fb2_bytes(b"<!-- <fictionbook --><html><body>nope</body></html>")
				.is_err()
		);

		let dir = tempfile::tempdir().unwrap();
		let bomb_zip = dir.path().join("bomb.fb2.zip");
		{
			let f = std::fs::File::create(&bomb_zip).unwrap();
			let mut z = zip::ZipWriter::new(f);
			let opts = zip::write::FileOptions::<()>::default()
				.compression_method(zip::CompressionMethod::Deflated);
			z.start_file("bomb.fb2", opts).unwrap();
			let zeros = vec![b' '; 2 * 1024 * 1024];
			z.write_all(&zeros).unwrap();
			z.finish().unwrap();
		}
		assert!(
			validate_fb2_zip_reader(std::fs::File::open(&bomb_zip).unwrap()).is_err()
		);
	}

	#[test]
	fn test_koi8r_and_utf16_variants() {
		let body = "<FictionBook><description><title-info><book-title>Книга</book-title><lang>ru</lang></title-info></description><body><section><title><p>Часть</p></title><p>Текст</p></section></body></FictionBook>";

		// KOI8-R with XML encoding prolog
		let xml_koi8 = format!("<?xml version=\"1.0\" encoding=\"koi8-r\"?>\n{body}");
		let (koi8_bytes, _, had_err) = encoding_rs::KOI8_R.encode(&xml_koi8);
		assert!(!had_err);
		let dir = tempfile::tempdir().unwrap();
		let koi8_path = dir.path().join("koi8.fb2");
		std::fs::write(&koi8_path, koi8_bytes.as_ref()).unwrap();
		assert!(validate_fb2_bytes(koi8_bytes.as_ref()).is_ok());
		let koi8_pub = load_fb2_publication(&koi8_path).unwrap();
		assert_eq!(koi8_pub.metadata.title.as_deref(), Some("Книга"));
		assert!(koi8_pub.chapters[0].xhtml.contains("Текст"));

		// UTF-16LE and UTF-16BE (with BOM and BOM-less)
		let xml_utf16 = format!("<?xml version=\"1.0\" encoding=\"utf-16\"?>\n{body}");
		let u16_units: Vec<u16> = xml_utf16.encode_utf16().collect();
		let mut le_no_bom = Vec::with_capacity(u16_units.len() * 2);
		let mut be_no_bom = Vec::with_capacity(u16_units.len() * 2);
		for unit in &u16_units {
			le_no_bom.extend_from_slice(&unit.to_le_bytes());
			be_no_bom.extend_from_slice(&unit.to_be_bytes());
		}

		let mut le_bom = vec![0xFFu8, 0xFE];
		le_bom.extend_from_slice(&le_no_bom);
		let mut be_bom = vec![0xFEu8, 0xFF];
		be_bom.extend_from_slice(&be_no_bom);

		for (idx, payload) in [le_bom, be_bom, le_no_bom, be_no_bom]
			.into_iter()
			.enumerate()
		{
			let p = dir.path().join(format!("u16_{idx}.fb2"));
			std::fs::write(&p, &payload).unwrap();
			assert!(validate_fb2_bytes(&payload).is_ok());
			let pub_doc = load_fb2_publication(&p).unwrap();
			assert_eq!(pub_doc.metadata.title.as_deref(), Some("Книга"));
			assert!(pub_doc.chapters[0].xhtml.contains("Текст"));
		}
	}

	#[test]
	fn test_structural_edge_cases_hashing_and_cache_invalidation() {
		let dir = tempfile::tempdir().unwrap();

		// Empty body & missing metadata / missing cover
		let minimal_path = dir.path().join("minimal.fb2");
		std::fs::write(
			&minimal_path,
			r#"<FictionBook><description/><body/></FictionBook>"#,
		)
		.unwrap();
		let processor = Fb2Processor;
		let min_processed = processor
			.process(
				&minimal_path,
				MediaProcessorOptions {
					process_metadata: false,
					..Default::default()
				},
			)
			.unwrap();
		assert!(min_processed.metadata.is_none());
		assert!(min_processed.pages >= 1);
		assert!(matches!(
			get_cover(&minimal_path),
			Err(MediaProcessorError::CoverNotFound)
		));

		// Rich structural elements, case-insensitive binary ID, synthesized nested TOC IDs,
		// container section splitting, footnotes omitted from TOC, invalid/non-image binaries skipped.
		let rich_path = dir.path().join("rich.fb2");
		let rich_xml = format!(
			r##"<?xml version="1.0" encoding="utf-8"?>
<FictionBook xmlns="http://www.gribuser.ru/xml/fictionbook/2.0" xmlns:l="http://www.w3.org/1999/xlink">
  <description><title-info>
    <book-title>Rich Book</book-title>
    <coverpage><image l:href="#Cover.PNG"/></coverpage>
  </title-info></description>
  <body>
    <section>
      <title><p>Part I</p></title>
      <section>
        <title><p>Ch 1</p></title>
        <poem><stanza><v>Line one</v></stanza></poem>
        <cite><p>Quote</p><text-author>Sage</text-author></cite>
        <section>
          <title><p>Nested Untracked</p></title>
          <p>Inside nested</p>
        </section>
      </section>
      <section>
        <title><p>Ch 2</p></title>
        <p>Second chapter</p>
      </section>
    </section>
  </body>
  <body name="notes">
    <section id="fn1"><title><p>Note 1</p></title><p>Detail</p></section>
  </body>
  <binary id="bad_b64" content-type="image/png">!!!not-base64!!!</binary>
  <binary id="bad_svg" content-type="image/svg+xml">PHN2Zy8+</binary>
  <binary id="cover.png" content-type="image/png">{SAMPLE_PNG_BASE64}</binary>
</FictionBook>"##
		);
		std::fs::write(&rich_path, rich_xml).unwrap();

		let pub_doc = load_fb2_publication(&rich_path).unwrap();
		assert_eq!(pub_doc.resources.len(), 1);
		// Cover + Ch 1 + Ch 2 + Notes
		assert_eq!(pub_doc.chapters.len(), 4);
		// Part I (wrapping Ch 1 + Ch 2) + Notes (without fn1 child)
		assert_eq!(pub_doc.toc.len(), 2);
		assert_eq!(pub_doc.toc[0].label, "Part I");
		assert_eq!(pub_doc.toc[0].children.len(), 2);
		assert_eq!(pub_doc.toc[0].children[0].children.len(), 1);
		let nested_href = &pub_doc.toc[0].children[0].children[0].href;
		assert!(nested_href.contains("#fb2-sec-"));
		assert!(pub_doc.toc[1].children.is_empty());
		assert!(pub_doc.chapters[1].xhtml.contains("class=\"fb2-poem\""));
		assert!(pub_doc.chapters[1].xhtml.contains("class=\"fb2-cite\""));

		// get_page and get_page_content_types
		let (p1_ct, _) = processor.get_page(&rich_path, 1).unwrap();
		assert_eq!(p1_ct, ContentType::PNG);
		let (p2_ct, _) = processor.get_page(&rich_path, 2).unwrap();
		assert_eq!(p2_ct, ContentType::XHTML);
		let cts = processor
			.get_page_content_types(&rich_path, vec![1, 2])
			.unwrap();
		assert_eq!(cts.get(&1), Some(&ContentType::PNG));
		assert_eq!(cts.get(&2), Some(&ContentType::XHTML));

		// Cache invalidation on disk modification
		std::fs::write(
			&rich_path,
			r#"<FictionBook><description><title-info><book-title>Updated Title</book-title></title-info></description><body><section><p>New body</p></section></body></FictionBook>"#,
		)
		.unwrap();
		let updated = load_fb2_publication(&rich_path).unwrap();
		assert_eq!(updated.metadata.title.as_deref(), Some("Updated Title"));

		// generate_stump_hash on two distinct compressed .fb2.zip files
		let z1 = dir.path().join("a.fb2.zip");
		let z2 = dir.path().join("b.fb2.zip");
		for (p, word) in [(&z1, "alpha"), (&z2, "bravo")] {
			let f = std::fs::File::create(p).unwrap();
			let mut z = zip::ZipWriter::new(f);
			let opts = zip::write::FileOptions::<()>::default()
				.compression_method(zip::CompressionMethod::Deflated);
			z.start_file("book.fb2", opts).unwrap();
			let payload = format!(
				"<FictionBook><description><title-info><book-title>{word}</book-title></title-info></description><body><section><p>{}</p></section></body></FictionBook>",
				word.repeat(200)
			);
			z.write_all(payload.as_bytes()).unwrap();
			z.finish().unwrap();
		}
		let h1 = processor.generate_stump_hash(&z1).unwrap();
		let h2 = processor.generate_stump_hash(&z2).unwrap();
		assert_ne!(h1, h2);
	}
}
