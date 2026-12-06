//! FictionBook 2.0 (`.fb2` and `.fb2.zip`) media processor and XHTML publication builder.
//!
//! Keeps source `.fb2` / `.fb2.zip` files unmodified on disk while exposing metadata,
//! covers, chapterized XHTML 1.1 spine items, embedded image resources, and table of
//! contents to both `MediaProcessor` and Stump's Readium Web Publication pipeline.

pub mod parser;
pub mod xhtml;

use std::{
	collections::{HashMap, VecDeque},
	path::{Path, PathBuf},
	sync::{Arc, LazyLock, Mutex},
	time::SystemTime,
};

use crate::{
	fs_utils::{
		ContentType,
		hash::{self, generate_koreader_hash},
	},
	media::processor::{
		AnalyzedPage, GeneratedFileHashes, MediaProcessor, MediaProcessorOptions,
		ProcessedMediaFile, error::MediaProcessorError,
	},
	metadata::ProcessedMediaMetadata,
};

pub use parser::{validate_fb2_bytes, validate_fb2_zip_reader};
pub use xhtml::{Fb2Chapter, Fb2Publication, Fb2Resource, Fb2TocEntry};

const FB2_CACHE_CAPACITY: usize = 4;

#[derive(Clone, PartialEq, Eq)]
struct CacheKey {
	path: PathBuf,
	modified: Option<SystemTime>,
	len: u64,
}

struct CachedFb2 {
	key: CacheKey,
	publication: Arc<Fb2Publication>,
}

static FB2_CACHE: LazyLock<Mutex<VecDeque<CachedFb2>>> =
	LazyLock::new(|| Mutex::new(VecDeque::with_capacity(FB2_CACHE_CAPACITY)));

/// A file processor for `.fb2` and `.fb2.zip` FictionBook files.
pub struct Fb2Processor;

/// Load and parse an `.fb2` or `.fb2.zip` book into a cached `Fb2Publication`.
pub fn load_fb2_publication(
	path: &Path,
) -> Result<Arc<Fb2Publication>, MediaProcessorError> {
	let meta = std::fs::metadata(path)?;
	let key = CacheKey {
		path: path.to_path_buf(),
		modified: meta.modified().ok(),
		len: meta.len(),
	};

	if let Ok(mut cache) = FB2_CACHE.lock() {
		if let Some(pos) = cache.iter().position(|entry| entry.key == key) {
			if let Some(entry) = cache.remove(pos) {
				let pub_arc = entry.publication.clone();
				cache.push_front(entry);
				return Ok(pub_arc);
			}
		}
	}

	let xml = parser::read_fb2_xml_string(path)?;
	let parsed = parser::parse_fb2_xml(&xml)?;
	let publication = Arc::new(xhtml::build_fb2_publication(parsed));

	if let Ok(mut cache) = FB2_CACHE.lock() {
		cache.retain(|entry| entry.key.path != key.path);
		if cache.len() >= FB2_CACHE_CAPACITY {
			cache.pop_back();
		}
		cache.push_front(CachedFb2 {
			key,
			publication: publication.clone(),
		});
	}

	Ok(publication)
}

/// Extract the cover image from an `.fb2` or `.fb2.zip` file.
pub fn get_cover(path: &Path) -> Result<(ContentType, Vec<u8>), MediaProcessorError> {
	let pub_doc = load_fb2_publication(path)?;
	let cover_path = pub_doc
		.cover_resource_path
		.as_deref()
		.ok_or(MediaProcessorError::CoverNotFound)?;
	let resource = pub_doc
		.resources
		.get(cover_path)
		.ok_or(MediaProcessorError::CoverNotFound)?;
	Ok((resource.content_type, resource.data.clone()))
}

/// Retrieve a virtual chapter XHTML or embedded image resource by package-relative path.
pub fn get_resource_by_path(
	path: &Path,
	resource_path: &Path,
) -> Result<(ContentType, Vec<u8>), MediaProcessorError> {
	let pub_doc = load_fb2_publication(path)?;
	let key = normalize_fb2_resource_path(resource_path);

	if let Some(chapter) = pub_doc.chapters.iter().find(|ch| ch.package_path == key) {
		return Ok((ContentType::XHTML, chapter.xhtml.as_bytes().to_vec()));
	}

	if let Some(resource) = pub_doc.resources.get(&key) {
		return Ok((resource.content_type, resource.data.clone()));
	}

	Err(MediaProcessorError::Fb2Read(format!(
		"Resource not found in FB2 publication: {key}"
	)))
}

fn normalize_fb2_resource_path(path: &Path) -> String {
	let path_str = path.to_string_lossy().replace('\\', "/");
	let mut parts = Vec::new();
	for component in Path::new(&path_str).components() {
		match component {
			std::path::Component::Normal(c) => {
				parts.push(c.to_string_lossy().into_owned());
			},
			std::path::Component::ParentDir => {
				parts.pop();
			},
			std::path::Component::CurDir
			| std::path::Component::RootDir
			| std::path::Component::Prefix(_) => {},
		}
	}
	parts.join("/")
}

impl MediaProcessor for Fb2Processor {
	fn generate_stump_hash(&self, path: &Path) -> Result<String, MediaProcessorError> {
		let pub_doc = load_fb2_publication(path)?;
		let sample_size: u64 = pub_doc
			.chapters
			.iter()
			.take(6)
			.map(|ch| ch.xhtml.len() as u64)
			.sum();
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
		let pub_doc = load_fb2_publication(path)?;
		Ok(Some(pub_doc.metadata.into_processed_metadata()))
	}

	fn process(
		&self,
		path: &Path,
		options: MediaProcessorOptions,
	) -> Result<ProcessedMediaFile, MediaProcessorError> {
		let pub_doc = load_fb2_publication(path)?;
		let metadata = pub_doc.metadata.into_processed_metadata();
		let pages = pub_doc.synthetic_pages;
		let hashes = self.generate_hashes(path, options)?;

		Ok(ProcessedMediaFile {
			path: path.to_path_buf(),
			hash: hashes.stump,
			koreader_hash: hashes.koreader,
			metadata: Some(metadata),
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
		let pub_doc = load_fb2_publication(path)?;
		Ok(pub_doc.synthetic_pages)
	}

	fn get_page_content_types(
		&self,
		path: &Path,
		pages: Vec<i32>,
	) -> Result<HashMap<i32, ContentType>, MediaProcessorError> {
		let pub_doc = load_fb2_publication(path)?;
		let mut content_types = HashMap::new();

		for page in pages {
			if page == 1 {
				let (ct, _) = get_cover(path)?;
				content_types.insert(page, ct);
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
			.process(&path, MediaProcessorOptions::default())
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
		let (img_ct, _) =
			get_resource_by_path(&path, Path::new("images/cover.png")).unwrap();
		assert_eq!(img_ct, ContentType::PNG);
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
}
