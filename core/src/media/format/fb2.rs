use std::{
	collections::{HashMap, HashSet},
	fs::File,
	io::{BufReader, Read},
	path::{Path, PathBuf},
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use models::shared::{
	enums::OrganizationMode,
	format::{FormatCapabilities, ProgressModel, ReaderEngine, ThumbnailCapability},
};
use quick_xml::{
	Reader,
	escape::unescape,
	events::{BytesStart, Event},
};
use tokio_util::sync::CancellationToken;
use zip::ZipArchive;

use crate::{
	config::StumpConfig,
	fs_utils::{ContentType, hash},
	media::{
		format::{
			FormatDescriptor, MediaFormatHandler, OpenPublication, PublicationMetadata,
			PublicationResource, PublicationResourceData, PublicationRootInfo,
			PublicationSource, PublicationSpineItem, PublicationTocEntry, ReadSeek,
			SpineSearchText, traits::validate_magic_bytes,
		},
		processor::{
			MediaProcessorOptions, ProcessedMediaFile, error::MediaProcessorError,
		},
	},
	metadata::ProcessedMediaMetadata,
	readium::{EpubSearchError, ReadiumError, search::extract_searchable_text},
};

/// Maximum decompressed/raw FB2 XML size accepted to guard against zip bombs and OOM.
const MAX_FB2_XML_BYTES: usize = 64 * 1024 * 1024;
/// Sample size inspected when validating uploaded FB2 XML files.
const UPLOAD_XML_SAMPLE_BYTES: usize = 4096;
/// ZIP local file header magic bytes (`PK\x03\x04`).
const ZIP_MAGIC: &[u8; 4] = b"PK\x03\x04";

const FB2_STYLESHEET_PATH: &str = "styles/fb2.css";
const FB2_STYLESHEET_CSS: &str = r#"
body {
	line-height: 1.6;
	margin: 0 auto;
	padding: 0 1em;
}
h1, h2, h3, h4, h5, h6 {
	line-height: 1.25;
	margin-top: 1.25em;
	margin-bottom: 0.6em;
	page-break-after: avoid;
	break-after: avoid;
}
p {
	margin: 0.45em 0;
	text-indent: 1.2em;
}
p.subtitle {
	text-indent: 0;
	text-align: center;
	font-weight: 600;
	margin: 1em 0;
}
p.empty-line {
	text-indent: 0;
	height: 1em;
	margin: 0;
}
blockquote.epigraph, blockquote.cite {
	margin: 1em 1.5em;
	font-style: italic;
}
p.text-author {
	text-indent: 0;
	text-align: right;
	font-style: italic;
	margin-top: 0.25em;
}
div.poem {
	margin: 1em 1.5em;
}
div.stanza {
	margin-bottom: 0.8em;
}
p.verse {
	text-indent: 0;
	margin: 0.15em 0;
}
figure.illustration, div.cover {
	margin: 1em 0;
	text-align: center;
}
img {
	max-width: 100%;
	height: auto;
}
table {
	border-collapse: collapse;
	margin: 1em auto;
	max-width: 100%;
}
th, td {
	border: 1px solid currentColor;
	padding: 0.35em 0.6em;
}
a.note-ref {
	vertical-align: super;
	font-size: 0.8em;
	text-decoration: none;
}
"#;

/// Format handler for FictionBook 2 (`.fb2` and `.fb2.zip`) ebooks.
pub struct Fb2Format;

const DESCRIPTOR: FormatDescriptor = FormatDescriptor {
	id: "fb2",
	display_name: "FB2",
	extensions: &["fb2.zip", "fb2"],
	upload_extensions: &["fb2.zip", "fb2"],
	content_type: ContentType::FB2,
	fallback_content_types: &[],
	accepted_upload_mimes: &[
		"application/x-fictionbook+xml",
		"application/xml",
		"text/xml",
		"application/zip",
	],
	capabilities: FormatCapabilities {
		default_reader: Some(ReaderEngine::Reflowable),
		supports_native_viewer: false,
		progress_model: ProgressModel::Locator,
		thumbnail: ThumbnailCapability::CoverOnly,
		supports_page_analysis: false,
		supports_readium: true,
		supports_search: true,
		supports_opds_pse: false,
		supports_kobo_sync: false,
	},
};

impl MediaFormatHandler for Fb2Format {
	fn descriptor(&self) -> &'static FormatDescriptor {
		&DESCRIPTOR
	}

	fn validate_upload(
		&self,
		file_name: &str,
		reader: &mut dyn ReadSeek,
	) -> Result<(), MediaProcessorError> {
		if is_fb2_zip_name(file_name) {
			let mut magic = Vec::with_capacity(128);
			reader.take(128).read_to_end(&mut magic)?;
			reader.rewind()?;
			validate_magic_bytes(file_name, &magic, &["application/zip"])?;

			let mut archive = ZipArchive::new(&mut *reader)?;
			let entry_index = find_fb2_entry_in_zip(&archive).ok_or_else(|| {
				MediaProcessorError::UnsupportedFile(format!(
					"FB2 zip archive {file_name} does not contain an .fb2 document"
				))
			})?;
			let entry = archive.by_index(entry_index)?;
			let mut sample = Vec::with_capacity(UPLOAD_XML_SAMPLE_BYTES);
			entry
				.take(UPLOAD_XML_SAMPLE_BYTES as u64)
				.read_to_end(&mut sample)?;
			drop(archive);
			reader.rewind()?;

			if !looks_like_fb2_xml(&sample) {
				return Err(MediaProcessorError::UnsupportedFile(format!(
					"FB2 zip archive {file_name} does not contain valid FictionBook XML"
				)));
			}
			return Ok(());
		}

		let mut sample = Vec::with_capacity(UPLOAD_XML_SAMPLE_BYTES);
		reader
			.take(UPLOAD_XML_SAMPLE_BYTES as u64)
			.read_to_end(&mut sample)?;
		reader.rewind()?;

		if !looks_like_fb2_xml(&sample) {
			return Err(MediaProcessorError::UnsupportedFile(format!(
				"File {file_name} does not contain valid FictionBook XML"
			)));
		}
		Ok(())
	}

	fn validate_upload_stream(
		&self,
		file_name: &str,
		reader: &mut dyn Read,
	) -> Result<(), MediaProcessorError> {
		if is_fb2_zip_name(file_name) {
			let mut magic = Vec::with_capacity(128);
			reader.take(128).read_to_end(&mut magic)?;
			return validate_magic_bytes(file_name, &magic, &["application/zip"]);
		}

		let mut sample = Vec::with_capacity(UPLOAD_XML_SAMPLE_BYTES);
		reader
			.take(UPLOAD_XML_SAMPLE_BYTES as u64)
			.read_to_end(&mut sample)?;
		if !looks_like_fb2_xml(&sample) {
			return Err(MediaProcessorError::UnsupportedFile(format!(
				"File {file_name} does not contain valid FictionBook XML"
			)));
		}
		Ok(())
	}

	fn generate_stump_hash(&self, path: &Path) -> Result<String, MediaProcessorError> {
		let file_len = std::fs::metadata(path)?.len();
		if file_len == 0 {
			return Err(MediaProcessorError::FileTooSmall);
		}
		Ok(hash::generate(path, file_len)?)
	}

	fn process_metadata(
		&self,
		path: &Path,
		_organization_mode: OrganizationMode,
		_config: &StumpConfig,
	) -> Result<Option<ProcessedMediaMetadata>, MediaProcessorError> {
		let xml = read_fb2_xml(path)?;
		let meta = parse_fb2_metadata(&xml)?;
		Ok(Some(meta.into_processed_metadata()))
	}

	fn process(
		&self,
		path: &Path,
		options: &MediaProcessorOptions,
		config: &StumpConfig,
	) -> Result<ProcessedMediaFile, MediaProcessorError> {
		let xml = read_fb2_xml(path)?;
		let doc = parse_fb2_document(&xml, path)?;

		let metadata = if options.process_metadata {
			Some(doc.metadata.into_processed_metadata())
		} else {
			None
		};

		// Synthetic ADE-style page count matching EPUB's 1024-byte page model.
		let pages: i32 = doc
			.chapters
			.iter()
			.map(|chapter| {
				let p = (chapter.xhtml.len() as f64 / 1024.0).ceil() as i32;
				p.max(1)
			})
			.sum::<i32>()
			.max(1);

		let hashes = self.generate_hashes(path, options)?;
		let _ = config;

		Ok(ProcessedMediaFile {
			path: path.to_path_buf(),
			hash: hashes.stump,
			koreader_hash: hashes.koreader,
			metadata,
			pages,
		})
	}

	fn extract_cover(
		&self,
		path: &Path,
		_config: &StumpConfig,
	) -> Result<Option<(ContentType, Vec<u8>)>, MediaProcessorError> {
		let xml = read_fb2_xml(path)?;
		extract_fb2_cover(&xml)
	}

	fn cover_content_type(
		&self,
		path: &Path,
		_config: &StumpConfig,
	) -> Result<Option<ContentType>, MediaProcessorError> {
		let xml = read_fb2_xml(path)?;
		extract_fb2_cover_content_type(&xml)
	}

	fn as_publication(&self) -> Option<&dyn PublicationSource> {
		Some(self)
	}
}

impl PublicationSource for Fb2Format {
	fn open(&self, path: &Path) -> Result<Box<dyn OpenPublication>, ReadiumError> {
		let xml = read_fb2_xml(path)?;
		let doc = parse_fb2_document(&xml, path)?;
		Ok(Box::new(Fb2Publication {
			path: path.to_path_buf(),
			doc,
		}))
	}
}

/// Active FB2 publication backing Readium manifests, resource streaming, outlines, and search.
pub struct Fb2Publication {
	path: PathBuf,
	doc: ParsedFb2Document,
}

impl OpenPublication for Fb2Publication {
	fn fallback_title(&self) -> String {
		fallback_title_from_path(&self.path)
	}

	fn metadata(&mut self) -> Result<PublicationMetadata, ReadiumError> {
		let m = &self.doc.metadata;
		Ok(PublicationMetadata {
			title: m.title.clone(),
			identifier: m.isbn.clone().or_else(|| m.document_id.clone()),
			authors: m.authors.clone(),
			publisher: m.publisher.clone(),
			language: m.language.clone(),
			published: m.published.clone(),
			modified: m.modified.clone(),
			description: m.summary.clone(),
			number_of_pages: Some(self.doc.chapters.len() as u32),
			reading_progression: "ltr".to_string(),
		})
	}

	fn raw_spine_len(&self) -> usize {
		self.doc.chapters.len()
	}

	fn spine(&mut self) -> Result<Vec<PublicationSpineItem>, ReadiumError> {
		Ok(self
			.doc
			.chapters
			.iter()
			.enumerate()
			.map(|(spine_index, chapter)| PublicationSpineItem {
				spine_index,
				idref: chapter.id.clone(),
				id: Some(chapter.id.clone()),
				package_path: Some(chapter.package_path.clone()),
				media_type: "application/xhtml+xml".to_string(),
				title: chapter.title.clone(),
				linear: true,
				properties: None,
			})
			.collect())
	}

	fn resources(&mut self) -> Result<Vec<PublicationResource>, ReadiumError> {
		let mut out =
			Vec::with_capacity(self.doc.chapters.len() + self.doc.binaries.len() + 1);

		for chapter in &self.doc.chapters {
			out.push(PublicationResource {
				id: chapter.id.clone(),
				package_path: chapter.package_path.clone(),
				media_type: "application/xhtml+xml".to_string(),
				properties: None,
				is_spine_item: true,
			});
		}

		out.push(PublicationResource {
			id: "fb2-stylesheet".to_string(),
			package_path: FB2_STYLESHEET_PATH.to_string(),
			media_type: "text/css".to_string(),
			properties: None,
			is_spine_item: false,
		});

		for binary in &self.doc.binaries {
			let is_cover = self
				.doc
				.cover_binary_id
				.as_deref()
				.is_some_and(|cid| cid == binary.id);
			out.push(PublicationResource {
				id: binary.id.clone(),
				package_path: binary.resource_path.clone(),
				media_type: binary.media_type.clone(),
				properties: is_cover.then(|| "cover-image".to_string()),
				is_spine_item: false,
			});
		}

		Ok(out)
	}

	fn toc(&mut self) -> Result<Vec<PublicationTocEntry>, ReadiumError> {
		Ok(self.doc.toc.clone())
	}

	fn root_info(&mut self) -> Result<PublicationRootInfo, ReadiumError> {
		let mut raw_metadata: HashMap<String, Vec<String>> = HashMap::new();
		if let Some(ref title) = self.doc.metadata.title {
			raw_metadata.insert("title".to_string(), vec![title.clone()]);
		}
		if !self.doc.metadata.authors.is_empty() {
			raw_metadata.insert("creator".to_string(), self.doc.metadata.authors.clone());
		}
		if let Some(ref lang) = self.doc.metadata.language {
			raw_metadata.insert("language".to_string(), vec![lang.clone()]);
		}
		if let Some(ref publisher) = self.doc.metadata.publisher {
			raw_metadata.insert("publisher".to_string(), vec![publisher.clone()]);
		}
		if let Some(ref summary) = self.doc.metadata.summary {
			raw_metadata.insert("description".to_string(), vec![summary.clone()]);
		}

		Ok(PublicationRootInfo {
			root_base: String::new(),
			root_file: "book.fb2".to_string(),
			extra_css: vec![FB2_STYLESHEET_PATH.to_string()],
			raw_metadata,
		})
	}

	fn read_resource(
		&mut self,
		normalized_path: &str,
	) -> Result<PublicationResourceData, ReadiumError> {
		let clean_path = normalized_path.trim_start_matches('/');

		if clean_path == FB2_STYLESHEET_PATH {
			return Ok(PublicationResourceData {
				media_type: "text/css".to_string(),
				bytes: FB2_STYLESHEET_CSS.as_bytes().to_vec(),
			});
		}

		if let Some(chapter) = self
			.doc
			.chapters
			.iter()
			.find(|c| c.package_path == clean_path)
		{
			return Ok(PublicationResourceData {
				media_type: "application/xhtml+xml".to_string(),
				bytes: chapter.xhtml.as_bytes().to_vec(),
			});
		}

		if let Some(binary) = self
			.doc
			.binaries
			.iter()
			.find(|b| b.resource_path == clean_path)
		{
			let bytes = decode_fb2_base64(&binary.base64_data).map_err(|e| {
				ReadiumError::EpubRead(format!(
					"Failed to decode FB2 binary {}: {e}",
					binary.id
				))
			})?;
			let media_type = resolve_binary_mime(&binary.media_type, &bytes);
			return Ok(PublicationResourceData { media_type, bytes });
		}

		Err(ReadiumError::ResourceNotFound(normalized_path.to_string()))
	}

	fn position_weight(&mut self, spine_index: usize) -> Option<usize> {
		self.doc.chapters.get(spine_index).map(|c| c.xhtml.len())
	}

	fn search_weight(&mut self, spine_index: usize) -> Option<usize> {
		self.doc.chapters.get(spine_index).map(|c| c.xhtml.len())
	}

	fn read_spine_searchable_text(
		&mut self,
		spine_index: usize,
		remaining_byte_budget: usize,
		max_item_bytes: usize,
		cancel: &CancellationToken,
	) -> Result<SpineSearchText, EpubSearchError> {
		if cancel.is_cancelled() {
			return Err(EpubSearchError::Cancelled);
		}
		let Some(chapter) = self.doc.chapters.get(spine_index) else {
			return Ok(SpineSearchText::Skip);
		};
		let len = chapter.xhtml.len();
		if len == 0 || len > max_item_bytes {
			return Ok(SpineSearchText::TruncatedSkip);
		}
		if len > remaining_byte_budget {
			return Ok(SpineSearchText::BudgetExceeded);
		}
		let plain = extract_searchable_text(chapter.xhtml.as_bytes());
		if plain.is_empty() {
			return Ok(SpineSearchText::Skip);
		}
		Ok(SpineSearchText::Text {
			plain,
			bytes_scanned: len,
		})
	}
}

// ---------------------------------------------------------------------------
// File reading, zip extraction, and encoding detection
// ---------------------------------------------------------------------------

fn is_fb2_zip_name(file_name: &str) -> bool {
	let base = file_name.rsplit(['/', '\\']).next().unwrap_or(file_name);
	base.len() > ".fb2.zip".len()
		&& base
			.get(base.len() - ".fb2.zip".len()..)
			.is_some_and(|s| s.eq_ignore_ascii_case(".fb2.zip"))
}

fn fallback_title_from_path(path: &Path) -> String {
	let name = path
		.file_name()
		.and_then(|n| n.to_str())
		.unwrap_or_default();
	if is_fb2_zip_name(name) {
		let stem = &name[..name.len() - ".fb2.zip".len()];
		if !stem.is_empty() {
			return stem.to_string();
		}
	}
	path.file_stem()
		.map(|s| s.to_string_lossy().to_string())
		.filter(|s| !s.is_empty())
		.unwrap_or_else(|| "Untitled".to_string())
}

fn find_fb2_entry_in_zip<R: Read + std::io::Seek>(
	archive: &ZipArchive<R>,
) -> Option<usize> {
	let mut xml_fallback: Option<usize> = None;
	let mut file_count = 0usize;

	for idx in 0..archive.len() {
		let Some(name) = archive.name_for_index(idx) else {
			continue;
		};
		if name.ends_with('/') || name.starts_with("__MACOSX/") {
			continue;
		}
		let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
		if base.is_empty() || base.starts_with('.') {
			continue;
		}
		file_count += 1;
		if base.len() > 4
			&& base
				.get(base.len() - 4..)
				.is_some_and(|s| s.eq_ignore_ascii_case(".fb2"))
		{
			return Some(idx);
		}
		if base.len() > 4
			&& base
				.get(base.len() - 4..)
				.is_some_and(|s| s.eq_ignore_ascii_case(".xml"))
			&& xml_fallback.is_none()
		{
			xml_fallback = Some(idx);
		}
	}

	if file_count == 1 { xml_fallback } else { None }
}

fn read_bounded<R: Read>(
	reader: R,
	max_bytes: usize,
) -> Result<Vec<u8>, MediaProcessorError> {
	let mut buf = Vec::new();
	reader.take((max_bytes + 1) as u64).read_to_end(&mut buf)?;
	if buf.len() > max_bytes {
		return Err(MediaProcessorError::UnsupportedFile(format!(
			"FB2 file exceeds maximum allowed size of {max_bytes} bytes"
		)));
	}
	if buf.is_empty() {
		return Err(MediaProcessorError::FileTooSmall);
	}
	Ok(buf)
}

fn read_fb2_xml(path: &Path) -> Result<String, MediaProcessorError> {
	let mut file = File::open(path)?;
	let mut header = [0u8; 4];
	let header_len = file.read(&mut header)?;
	if header_len == 0 {
		return Err(MediaProcessorError::FileTooSmall);
	}

	let is_zip = (header_len == 4 && &header == ZIP_MAGIC)
		|| path
			.file_name()
			.and_then(|n| n.to_str())
			.is_some_and(is_fb2_zip_name);

	let raw_bytes = if is_zip {
		let file = File::open(path)?;
		let mut archive = ZipArchive::new(BufReader::new(file))?;
		let entry_idx = find_fb2_entry_in_zip(&archive).ok_or_else(|| {
			MediaProcessorError::UnsupportedFile(format!(
				"FB2 zip archive {} does not contain an .fb2 entry",
				path.display()
			))
		})?;
		let entry = archive.by_index(entry_idx)?;
		read_bounded(entry, MAX_FB2_XML_BYTES)?
	} else {
		let file = File::open(path)?;
		read_bounded(BufReader::new(file), MAX_FB2_XML_BYTES)?
	};

	Ok(decode_fb2_xml_bytes(&raw_bytes))
}

fn decode_fb2_xml_bytes(bytes: &[u8]) -> String {
	if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
		return encoding_rs::UTF_8.decode(rest).0.into_owned();
	}
	if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
		return encoding_rs::UTF_16LE.decode(rest).0.into_owned();
	}
	if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
		return encoding_rs::UTF_16BE.decode(rest).0.into_owned();
	}

	let head_len = bytes.len().min(512);
	let head_latin1 = String::from_utf8_lossy(&bytes[..head_len]);
	if let Some(label) = extract_xml_encoding_label(&head_latin1) {
		if let Some(enc) = encoding_rs::Encoding::for_label(label.as_bytes()) {
			return enc.decode(bytes).0.into_owned();
		}
	}

	encoding_rs::UTF_8.decode(bytes).0.into_owned()
}

fn extract_xml_encoding_label(prolog: &str) -> Option<&str> {
	let decl_start = prolog.find("<?xml")?;
	let decl_end = prolog[decl_start..].find("?>")?;
	let decl = &prolog[decl_start..decl_start + decl_end];
	let enc_pos = decl.to_ascii_lowercase().find("encoding")?;
	let after_key = decl[enc_pos + "encoding".len()..].trim_start();
	let after_eq = after_key.strip_prefix('=')?.trim_start();
	let quote = after_eq.chars().next()?;
	if quote != '"' && quote != '\'' {
		return None;
	}
	let rest = &after_eq[1..];
	let end = rest.find(quote)?;
	let label = rest[..end].trim();
	(!label.is_empty()).then_some(label)
}

fn looks_like_fb2_xml(sample: &[u8]) -> bool {
	if sample.is_empty() {
		return false;
	}
	// Reject obvious non-XML binary payloads (images, PDF, ZIP, RAR, executables, etc.).
	if let Some(kind) = infer::get(sample) {
		let mime = kind.mime_type();
		if mime != "text/xml" && mime != "application/xml" {
			return false;
		}
	}

	let decoded = decode_fb2_xml_bytes(sample);
	let trimmed = decoded.trim_start_matches('\u{FEFF}').trim_start();
	if !trimmed.starts_with('<') {
		return false;
	}
	let lower = trimmed.to_ascii_lowercase();
	lower.contains("<fictionbook")
}

// ---------------------------------------------------------------------------
// FB2 Metadata & Cover Parsing
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct Fb2Metadata {
	title: Option<String>,
	authors: Vec<String>,
	genres: Vec<String>,
	summary: Option<String>,
	tags: Vec<String>,
	language: Option<String>,
	series: Option<String>,
	number: Option<f64>,
	year: Option<i32>,
	month: Option<i32>,
	day: Option<i32>,
	published: Option<String>,
	modified: Option<String>,
	publisher: Option<String>,
	isbn: Option<String>,
	document_id: Option<String>,
	cover_binary_id: Option<String>,
}

impl Fb2Metadata {
	fn into_processed_metadata(self) -> ProcessedMediaMetadata {
		ProcessedMediaMetadata {
			title: self.title,
			series: self.series,
			number: self.number,
			summary: self.summary,
			genres: (!self.genres.is_empty()).then_some(self.genres),
			tags: (!self.tags.is_empty()).then_some(self.tags),
			language: self.language,
			year: self.year,
			month: self.month,
			day: self.day,
			identifier_isbn: self.isbn,
			writers: (!self.authors.is_empty()).then_some(self.authors),
			publisher: self.publisher,
			..Default::default()
		}
	}
}

#[derive(Debug, Default)]
struct AuthorParts {
	first_name: String,
	middle_name: String,
	last_name: String,
	nickname: String,
}

impl AuthorParts {
	fn into_display_name(self) -> Option<String> {
		let parts: Vec<&str> = [
			self.first_name.trim(),
			self.middle_name.trim(),
			self.last_name.trim(),
		]
		.into_iter()
		.filter(|s| !s.is_empty())
		.collect();
		if !parts.is_empty() {
			return Some(parts.join(" "));
		}
		let nick = self.nickname.trim();
		(!nick.is_empty()).then(|| nick.to_string())
	}
}

fn get_attr_value(
	e: &BytesStart<'_>,
	reader: &Reader<&[u8]>,
	target: &str,
) -> Option<String> {
	for attr in e.attributes().flatten() {
		let key_bytes = attr.key.as_ref();
		let key_str = std::str::from_utf8(key_bytes).ok()?;
		let local = key_str.rsplit(':').next().unwrap_or(key_str);
		if local.eq_ignore_ascii_case(target) {
			if let Ok(val) = attr.decode_and_unescape_value(reader.decoder()) {
				let trimmed = val.trim();
				if !trimmed.is_empty() {
					return Some(trimmed.to_string());
				}
			}
		}
	}
	None
}

fn parse_date_parts(raw: &str) -> (Option<i32>, Option<i32>, Option<i32>) {
	let trimmed = raw.trim();
	let mut parts = trimmed.split('-');
	let year = parts
		.next()
		.and_then(|y| y.get(..4).unwrap_or(y).parse::<i32>().ok());
	let month = parts
		.next()
		.and_then(|m| m.parse::<i32>().ok())
		.filter(|m| (1..=12).contains(m));
	let day = parts
		.next()
		.and_then(|d| d.get(..2).unwrap_or(d).parse::<i32>().ok())
		.filter(|d| (1..=31).contains(d));
	(year, month, day)
}

fn parse_fb2_metadata(xml: &str) -> Result<Fb2Metadata, MediaProcessorError> {
	let mut reader = Reader::from_str(xml);
	reader.config_mut().trim_text(false);

	let mut buf = Vec::new();
	let mut path_stack: Vec<String> = Vec::new();
	let mut meta = Fb2Metadata::default();
	let mut current_author: Option<AuthorParts> = None;
	let mut annotation_paragraphs: Vec<String> = Vec::new();
	let mut current_annotation_p = String::new();
	let mut current_text = String::new();
	let mut current_date_attr: Option<String> = None;

	loop {
		match reader.read_event_into(&mut buf) {
			Ok(Event::Start(ref e)) => {
				let local = local_name_lower(e.name().as_ref());
				path_stack.push(local.clone());

				if in_section(&path_stack, "title-info") {
					match local.as_str() {
						"author" => current_author = Some(AuthorParts::default()),
						"date" => {
							current_date_attr = get_attr_value(e, &reader, "value");
							current_text.clear();
						},
						"sequence" => {
							record_sequence(&mut meta, e, &reader);
						},
						"image" if path_stack.iter().any(|s| s == "coverpage") => {
							record_cover_href(&mut meta, e, &reader);
						},
						"p" if path_stack.iter().any(|s| s == "annotation") => {
							current_annotation_p.clear();
						},
						_ => current_text.clear(),
					}
				} else if in_section(&path_stack, "publish-info")
					|| in_section(&path_stack, "document-info")
				{
					if local == "date" {
						current_date_attr = get_attr_value(e, &reader, "value");
					}
					current_text.clear();
				}
			},
			Ok(Event::Empty(ref e)) => {
				let local = local_name_lower(e.name().as_ref());
				if in_section(&path_stack, "title-info") {
					if local == "sequence" {
						record_sequence(&mut meta, e, &reader);
					} else if local == "image"
						&& path_stack.iter().any(|s| s == "coverpage")
					{
						record_cover_href(&mut meta, e, &reader);
					}
				}
			},
			Ok(Event::Text(ref e)) => {
				let text = e.decode().unwrap_or_default();
				if in_section(&path_stack, "title-info")
					&& path_stack.iter().any(|s| s == "annotation")
				{
					current_annotation_p.push_str(&text);
				} else if in_section(&path_stack, "title-info")
					|| in_section(&path_stack, "publish-info")
					|| in_section(&path_stack, "document-info")
				{
					current_text.push_str(&text);
				}
			},
			Ok(Event::CData(ref e)) => {
				let text = e.decode().unwrap_or_default();
				if in_section(&path_stack, "title-info")
					&& path_stack.iter().any(|s| s == "annotation")
				{
					current_annotation_p.push_str(&text);
				} else if in_section(&path_stack, "title-info")
					|| in_section(&path_stack, "publish-info")
					|| in_section(&path_stack, "document-info")
				{
					current_text.push_str(&text);
				}
			},
			Ok(Event::GeneralRef(ref e)) => {
				let reference = e.decode().unwrap_or_default();
				let raw = format!("&{reference};");
				let val = unescape(&raw).map(|c| c.into_owned()).unwrap_or(raw);
				if in_section(&path_stack, "title-info")
					&& path_stack.iter().any(|s| s == "annotation")
				{
					current_annotation_p.push_str(&val);
				} else if in_section(&path_stack, "title-info")
					|| in_section(&path_stack, "publish-info")
					|| in_section(&path_stack, "document-info")
				{
					current_text.push_str(&val);
				}
			},
			Ok(Event::End(ref e)) => {
				let local = local_name_lower(e.name().as_ref());
				let in_title_info = in_section(&path_stack, "title-info");
				let in_publish_info = in_section(&path_stack, "publish-info");
				let in_doc_info = in_section(&path_stack, "document-info");

				if in_title_info {
					if let Some(author) = current_author.as_mut() {
						match local.as_str() {
							"first-name" => {
								author.first_name = current_text.trim().to_string()
							},
							"middle-name" => {
								author.middle_name = current_text.trim().to_string()
							},
							"last-name" => {
								author.last_name = current_text.trim().to_string()
							},
							"nickname" => {
								author.nickname = current_text.trim().to_string()
							},
							"author" => {
								if let Some(finished) = current_author.take() {
									if let Some(name) = finished.into_display_name() {
										meta.authors.push(name);
									}
								}
							},
							_ => {},
						}
					} else if path_stack.iter().any(|s| s == "annotation") {
						if local == "p" {
							let p = current_annotation_p.trim().to_string();
							if !p.is_empty() {
								annotation_paragraphs.push(p);
							}
							current_annotation_p.clear();
						} else if local == "annotation"
							&& !annotation_paragraphs.is_empty()
						{
							meta.summary = Some(annotation_paragraphs.join("\n\n"));
						}
					} else {
						let trimmed = current_text.trim();
						match local.as_str() {
							"book-title"
								if !trimmed.is_empty() && meta.title.is_none() =>
							{
								meta.title = Some(trimmed.to_string());
							},
							"genre" if !trimmed.is_empty() => {
								meta.genres.push(trimmed.to_string());
							},
							"keywords" if !trimmed.is_empty() => {
								for kw in trimmed.split([',', ';']) {
									let k = kw.trim();
									if !k.is_empty() && !meta.tags.iter().any(|t| t == k)
									{
										meta.tags.push(k.to_string());
									}
								}
							},
							"lang" if !trimmed.is_empty() && meta.language.is_none() => {
								meta.language = Some(trimmed.to_string());
							},
							"date" => {
								let date_str = current_date_attr
									.take()
									.filter(|s| !s.is_empty())
									.or_else(|| {
										(!trimmed.is_empty()).then(|| trimmed.to_string())
									});
								if let Some(ds) = date_str {
									let (y, m, d) = parse_date_parts(&ds);
									if meta.year.is_none() {
										meta.year = y;
										meta.month = m;
										meta.day = d;
									}
									if meta.published.is_none() {
										meta.published = Some(ds);
									}
								}
							},
							_ => {},
						}
					}
				} else if in_publish_info {
					let trimmed = current_text.trim();
					match local.as_str() {
						"publisher"
							if !trimmed.is_empty() && meta.publisher.is_none() =>
						{
							meta.publisher = Some(trimmed.to_string());
						},
						"year" if !trimmed.is_empty() && meta.year.is_none() => {
							let (y, m, d) = parse_date_parts(trimmed);
							meta.year = y;
							if meta.month.is_none() {
								meta.month = m;
							}
							if meta.day.is_none() {
								meta.day = d;
							}
							if meta.published.is_none() {
								meta.published = Some(trimmed.to_string());
							}
						},
						"isbn" if !trimmed.is_empty() && meta.isbn.is_none() => {
							meta.isbn = Some(trimmed.to_string());
						},
						_ => {},
					}
				} else if in_doc_info {
					let trimmed = current_text.trim();
					match local.as_str() {
						"id" if !trimmed.is_empty() && meta.document_id.is_none() => {
							meta.document_id = Some(trimmed.to_string());
						},
						"date" => {
							let date_str = current_date_attr
								.take()
								.filter(|s| !s.is_empty())
								.or_else(|| {
									(!trimmed.is_empty()).then(|| trimmed.to_string())
								});
							if meta.modified.is_none() {
								meta.modified = date_str;
							}
						},
						_ => {},
					}
				}

				current_text.clear();
				pop_matching(&mut path_stack, &local);

				// Stop early once </description> closes so metadata scanning doesn't walk the entire book body/binaries!
				if local == "description" {
					break;
				}
			},
			Ok(Event::Eof) => break,
			Err(e) => return Err(MediaProcessorError::MetadataXml(e)),
			_ => {},
		}
		buf.clear();
	}

	Ok(meta)
}

fn record_sequence(meta: &mut Fb2Metadata, e: &BytesStart<'_>, reader: &Reader<&[u8]>) {
	if meta.series.is_some() {
		return;
	}
	if let Some(name) = get_attr_value(e, reader, "name") {
		meta.series = Some(name);
		if let Some(num) = get_attr_value(e, reader, "number") {
			meta.number = num.parse::<f64>().ok();
		}
	}
}

fn record_cover_href(meta: &mut Fb2Metadata, e: &BytesStart<'_>, reader: &Reader<&[u8]>) {
	if meta.cover_binary_id.is_some() {
		return;
	}
	if let Some(href) = get_attr_value(e, reader, "href") {
		let id = href.trim_start_matches('#').trim();
		if !id.is_empty() {
			meta.cover_binary_id = Some(id.to_string());
		}
	}
}

fn in_section(stack: &[String], section: &str) -> bool {
	stack.iter().any(|s| s == "description") && stack.iter().any(|s| s == section)
}

fn local_name_lower(raw: &[u8]) -> String {
	let s = std::str::from_utf8(raw).unwrap_or_default();
	let local = s.rsplit(':').next().unwrap_or(s);
	local.to_ascii_lowercase()
}

fn pop_matching(stack: &mut Vec<String>, local: &str) {
	if let Some(pos) = stack.iter().rposition(|s| s == local) {
		stack.truncate(pos);
	}
}

fn decode_fb2_base64(raw: &str) -> Result<Vec<u8>, base64::DecodeError> {
	let cleaned: String = raw.chars().filter(|c| !c.is_ascii_whitespace()).collect();
	BASE64_STANDARD.decode(cleaned.as_bytes())
}

fn resolve_binary_mime(declared: &str, bytes: &[u8]) -> String {
	let ct = declared.trim().parse::<ContentType>().unwrap_or_default();
	if ct.is_image() {
		return ct.mime_type();
	}
	let sniffed = ContentType::from_bytes(bytes);
	if sniffed.is_image() {
		return sniffed.mime_type();
	}
	if !declared.trim().is_empty() {
		declared.trim().to_string()
	} else {
		"application/octet-stream".to_string()
	}
}

fn extract_fb2_cover(
	xml: &str,
) -> Result<Option<(ContentType, Vec<u8>)>, MediaProcessorError> {
	let meta = parse_fb2_metadata(xml)?;
	let binaries = scan_fb2_binaries(xml)?;
	let Some(cover) = select_cover_binary(&binaries, meta.cover_binary_id.as_deref())
	else {
		return Ok(None);
	};

	let bytes = decode_fb2_base64(&cover.base64_data).map_err(|e| {
		MediaProcessorError::Metadata(format!("Failed to decode FB2 cover image: {e}"))
	})?;
	if bytes.is_empty() {
		return Ok(None);
	}

	let declared_ct = cover
		.media_type
		.trim()
		.parse::<ContentType>()
		.unwrap_or_default();
	let ct = if declared_ct.is_image() {
		declared_ct
	} else {
		ContentType::from_bytes(&bytes)
	};
	if !ct.is_image() {
		return Ok(None);
	}

	Ok(Some((ct, bytes)))
}

fn extract_fb2_cover_content_type(
	xml: &str,
) -> Result<Option<ContentType>, MediaProcessorError> {
	let meta = parse_fb2_metadata(xml)?;
	let binaries = scan_fb2_binaries(xml)?;
	let Some(cover) = select_cover_binary(&binaries, meta.cover_binary_id.as_deref())
	else {
		return Ok(None);
	};

	let declared_ct = cover
		.media_type
		.trim()
		.parse::<ContentType>()
		.unwrap_or_default();
	if declared_ct.is_image() {
		return Ok(Some(declared_ct));
	}

	let bytes = decode_fb2_base64(&cover.base64_data).map_err(|e| {
		MediaProcessorError::Metadata(format!("Failed to decode FB2 cover image: {e}"))
	})?;
	let sniffed = ContentType::from_bytes(&bytes);
	Ok(sniffed.is_image().then_some(sniffed))
}

fn select_cover_binary<'a>(
	binaries: &'a [Fb2Binary],
	cover_id: Option<&str>,
) -> Option<&'a Fb2Binary> {
	if let Some(cid) = cover_id {
		if let Some(found) = binaries.iter().find(|b| b.id == cid) {
			return Some(found);
		}
		if let Some(found) = binaries.iter().find(|b| b.id.eq_ignore_ascii_case(cid)) {
			return Some(found);
		}
	}
	binaries.iter().find(|b| {
		b.id.to_ascii_lowercase().contains("cover")
			&& b.media_type
				.trim()
				.parse::<ContentType>()
				.is_ok_and(|ct| ct.is_image())
	})
}

// ---------------------------------------------------------------------------
// Full FB2 -> Virtual Readium Publication Parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Fb2Binary {
	id: String,
	resource_path: String,
	media_type: String,
	base64_data: String,
}

#[derive(Debug, Clone)]
struct Fb2Chapter {
	id: String,
	package_path: String,
	title: Option<String>,
	xhtml: String,
}

#[derive(Debug, Clone)]
struct ParsedFb2Document {
	metadata: Fb2Metadata,
	cover_binary_id: Option<String>,
	chapters: Vec<Fb2Chapter>,
	toc: Vec<PublicationTocEntry>,
	binaries: Vec<Fb2Binary>,
}

fn sanitize_resource_segment(raw: &str, used: &mut HashSet<String>) -> String {
	let mut cleaned: String = raw
		.chars()
		.map(|c| {
			if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
				c
			} else {
				'_'
			}
		})
		.collect();
	while cleaned.starts_with('.') {
		cleaned.remove(0);
	}
	if cleaned.is_empty() {
		cleaned = "image".to_string();
	}
	let mut candidate = cleaned.clone();
	let mut counter = 2usize;
	while !used.insert(candidate.clone()) {
		candidate = format!("{counter}_{cleaned}");
		counter += 1;
	}
	candidate
}

fn scan_fb2_binaries(xml: &str) -> Result<Vec<Fb2Binary>, MediaProcessorError> {
	let mut reader = Reader::from_str(xml);
	reader.config_mut().trim_text(false);
	let mut buf = Vec::new();
	let mut binaries = Vec::new();
	let mut used_names = HashSet::new();
	let mut active_binary: Option<(String, String, String)> = None;

	loop {
		match reader.read_event_into(&mut buf) {
			Ok(Event::Start(ref e)) => {
				if local_name_lower(e.name().as_ref()) == "binary" {
					let id = get_attr_value(e, &reader, "id").unwrap_or_default();
					let media_type = get_attr_value(e, &reader, "content-type")
						.unwrap_or_else(|| "application/octet-stream".to_string());
					if !id.is_empty() {
						active_binary = Some((id, media_type, String::new()));
					}
				}
			},
			Ok(Event::Text(ref e)) => {
				if let Some((_, _, data)) = active_binary.as_mut() {
					if let Ok(t) = e.decode() {
						data.push_str(&t);
					}
				}
			},
			Ok(Event::CData(ref e)) => {
				if let Some((_, _, data)) = active_binary.as_mut() {
					if let Ok(t) = e.decode() {
						data.push_str(&t);
					}
				}
			},
			Ok(Event::End(ref e)) => {
				if local_name_lower(e.name().as_ref()) == "binary" {
					if let Some((id, media_type, base64_data)) = active_binary.take() {
						let safe = sanitize_resource_segment(&id, &mut used_names);
						binaries.push(Fb2Binary {
							id,
							resource_path: format!("images/{safe}"),
							media_type,
							base64_data,
						});
					}
				}
			},
			Ok(Event::Eof) => break,
			Err(e) => return Err(MediaProcessorError::MetadataXml(e)),
			_ => {},
		}
		buf.clear();
	}

	Ok(binaries)
}

#[derive(Debug)]
struct DraftChapter {
	id: String,
	package_path: String,
	title: Option<String>,
	body_html: String,
}

#[derive(Debug)]
struct TocNodeDraft {
	label: String,
	href: String,
	children: Vec<TocNodeDraft>,
}

impl TocNodeDraft {
	fn into_entry(self, play_order: &mut u32) -> PublicationTocEntry {
		*play_order += 1;
		let current_order = *play_order;
		let children = self
			.children
			.into_iter()
			.map(|c| c.into_entry(play_order))
			.collect();
		PublicationTocEntry {
			label: self.label,
			href: self.href,
			media_type: Some("application/xhtml+xml".to_string()),
			play_order: current_order,
			children,
		}
	}
}

fn parse_fb2_document(
	xml: &str,
	path: &Path,
) -> Result<ParsedFb2Document, MediaProcessorError> {
	let metadata = parse_fb2_metadata(xml)?;
	let binaries = scan_fb2_binaries(xml)?;
	let cover_binary_id =
		select_cover_binary(&binaries, metadata.cover_binary_id.as_deref())
			.map(|b| b.id.clone());

	let binary_path_by_id: HashMap<String, String> = binaries
		.iter()
		.map(|b| (b.id.clone(), b.resource_path.clone()))
		.collect();

	let (mut draft_chapters, toc_drafts, anchor_to_chapter) =
		parse_fb2_bodies(xml, &binary_path_by_id)?;

	let lang = metadata.language.as_deref().unwrap_or("en");
	let fallback_title = fallback_title_from_path(path);
	let book_title = metadata.title.as_deref().unwrap_or(&fallback_title);

	let mut chapters = Vec::with_capacity(draft_chapters.len() + 1);

	if let Some(ref cid) = cover_binary_id {
		if let Some(res_path) = binary_path_by_id.get(cid) {
			let cover_body = format!(
				r#"<div class="cover"><img src="../{}" alt="{}"/></div>"#,
				escape_xml_attr(res_path),
				escape_xml_attr(book_title),
			);
			chapters.push(Fb2Chapter {
				id: "cover".to_string(),
				package_path: "chapters/cover.xhtml".to_string(),
				title: Some("Cover".to_string()),
				xhtml: wrap_xhtml("Cover", lang, &cover_body),
			});
		}
	}

	for draft in draft_chapters.drain(..) {
		let resolved_html = rewrite_internal_links(
			&draft.body_html,
			&draft.package_path,
			&anchor_to_chapter,
		);
		let title_str = draft.title.as_deref().unwrap_or(book_title);
		let xhtml = wrap_xhtml(title_str, lang, &resolved_html);
		chapters.push(Fb2Chapter {
			id: draft.id,
			package_path: draft.package_path,
			title: draft.title,
			xhtml,
		});
	}

	if chapters.is_empty() {
		let empty_body = format!("<h1>{}</h1>", escape_xml_text(book_title));
		chapters.push(Fb2Chapter {
			id: "section-0001".to_string(),
			package_path: "chapters/section-0001.xhtml".to_string(),
			title: Some(book_title.to_string()),
			xhtml: wrap_xhtml(book_title, lang, &empty_body),
		});
	}

	let mut play_order = 0u32;
	let toc = toc_drafts
		.into_iter()
		.map(|n| n.into_entry(&mut play_order))
		.collect();

	Ok(ParsedFb2Document {
		metadata,
		cover_binary_id,
		chapters,
		toc,
		binaries,
	})
}

type ParsedBodiesResult = (
	Vec<DraftChapter>,
	Vec<TocNodeDraft>,
	HashMap<String, String>,
);

fn parse_fb2_bodies(
	xml: &str,
	binary_path_by_id: &HashMap<String, String>,
) -> Result<ParsedBodiesResult, MediaProcessorError> {
	let mut reader = Reader::from_str(xml);
	reader.config_mut().trim_text(false);

	let mut buf = Vec::new();
	let mut draft_chapters: Vec<DraftChapter> = Vec::new();
	let mut toc_roots: Vec<TocNodeDraft> = Vec::new();
	let mut anchor_to_chapter: HashMap<String, String> = HashMap::new();

	let mut in_body = false;
	let mut body_index = 0usize;
	let mut body_is_notes = false;

	let mut section_depth = 0usize;
	let mut chapter_counter = 0usize;
	let mut auto_anchor_counter = 0usize;

	let mut current_chapter: Option<DraftChapter> = None;
	let mut pending_preamble = String::new();
	let mut pending_preamble_title: Option<String> = None;

	// Stack of active TOC nodes matching section_depth for the current chapter
	let mut toc_stack: Vec<TocNodeDraft> = Vec::new();

	// Track whether we're inside <title> so we can capture chapter/section titles
	let mut in_title = false;
	let mut title_text_buf = String::new();
	let mut title_heading_level = 1usize;

	// Track inline/block open tags to emit well-formed closing tags
	let mut tag_stack: Vec<&'static str> = Vec::new();

	loop {
		match reader.read_event_into(&mut buf) {
			Ok(Event::Start(ref e)) => {
				let local = local_name_lower(e.name().as_ref());

				if local == "body" && !in_body {
					in_body = true;
					body_index += 1;
					let body_name = get_attr_value(e, &reader, "name");
					body_is_notes = body_name
						.as_deref()
						.is_some_and(|n| n.eq_ignore_ascii_case("notes"))
						|| body_index > 1;
					section_depth = 0;
					pending_preamble.clear();
					pending_preamble_title = None;
					toc_stack.clear();

					if body_is_notes {
						let id = if body_name
							.as_deref()
							.is_some_and(|n| n.eq_ignore_ascii_case("notes"))
						{
							"notes".to_string()
						} else {
							format!("body-{body_index}")
						};
						let package_path = format!("chapters/{id}.xhtml");
						let default_title =
							body_name.unwrap_or_else(|| "Notes".to_string());
						current_chapter = Some(DraftChapter {
							id,
							package_path,
							title: Some(default_title),
							body_html: String::new(),
						});
					}
					buf.clear();
					continue;
				}

				if !in_body {
					buf.clear();
					continue;
				}

				let elem_id = get_attr_value(e, &reader, "id");

				match local.as_str() {
					"section" => {
						section_depth += 1;
						if !body_is_notes && section_depth == 1 {
							chapter_counter += 1;
							let id = format!("section-{chapter_counter:04}");
							let package_path = format!("chapters/{id}.xhtml");
							let mut body_html = String::new();
							if !pending_preamble.is_empty() {
								body_html.push_str(&pending_preamble);
								pending_preamble.clear();
							}
							if let Some(ref eid) = elem_id {
								anchor_to_chapter
									.insert(eid.clone(), package_path.clone());
								body_html.push_str(&format!(
									r#"<section id="{}">"#,
									escape_xml_attr(eid)
								));
							} else {
								body_html.push_str("<section>");
							}
							current_chapter = Some(DraftChapter {
								id,
								package_path: package_path.clone(),
								title: pending_preamble_title.take(),
								body_html,
							});
							toc_stack.push(TocNodeDraft {
								label: String::new(),
								href: package_path,
								children: Vec::new(),
							});
						} else if let Some(ch) = current_chapter.as_mut() {
							let anchor = elem_id.clone().unwrap_or_else(|| {
								auto_anchor_counter += 1;
								format!("sec-{auto_anchor_counter}")
							});
							anchor_to_chapter
								.insert(anchor.clone(), ch.package_path.clone());
							ch.body_html.push_str(&format!(
								r#"<section id="{}">"#,
								escape_xml_attr(&anchor)
							));
							if !body_is_notes {
								toc_stack.push(TocNodeDraft {
									label: String::new(),
									href: format!("{}#{}", ch.package_path, anchor),
									children: Vec::new(),
								});
							}
						}
					},
					"title" => {
						in_title = true;
						title_text_buf.clear();
						title_heading_level = section_depth.clamp(1, 6);
						let out =
							active_html_buf(&mut current_chapter, &mut pending_preamble);
						out.push_str(&format!("<h{title_heading_level}>"));
					},
					"subtitle" => {
						write_open_tag_with_id(
							&mut current_chapter,
							&mut pending_preamble,
							"p",
							Some("subtitle"),
							elem_id.as_deref(),
							&mut anchor_to_chapter,
						);
						tag_stack.push("p");
					},
					"p" => {
						if in_title {
							// Inside <title>, separate multiple <p> lines with a space
							if !title_text_buf.is_empty() {
								title_text_buf.push(' ');
							}
							let out = active_html_buf(
								&mut current_chapter,
								&mut pending_preamble,
							);
							out.push_str("<span>");
							tag_stack.push("span");
						} else {
							write_open_tag_with_id(
								&mut current_chapter,
								&mut pending_preamble,
								"p",
								None,
								elem_id.as_deref(),
								&mut anchor_to_chapter,
							);
							tag_stack.push("p");
						}
					},
					"emphasis" => {
						active_html_buf(&mut current_chapter, &mut pending_preamble)
							.push_str("<em>");
						tag_stack.push("em");
					},
					"strong" => {
						active_html_buf(&mut current_chapter, &mut pending_preamble)
							.push_str("<strong>");
						tag_stack.push("strong");
					},
					"strikethrough" => {
						active_html_buf(&mut current_chapter, &mut pending_preamble)
							.push_str("<del>");
						tag_stack.push("del");
					},
					"sub" => {
						active_html_buf(&mut current_chapter, &mut pending_preamble)
							.push_str("<sub>");
						tag_stack.push("sub");
					},
					"sup" => {
						active_html_buf(&mut current_chapter, &mut pending_preamble)
							.push_str("<sup>");
						tag_stack.push("sup");
					},
					"code" => {
						active_html_buf(&mut current_chapter, &mut pending_preamble)
							.push_str("<code>");
						tag_stack.push("code");
					},
					"epigraph" => {
						write_open_tag_with_id(
							&mut current_chapter,
							&mut pending_preamble,
							"blockquote",
							Some("epigraph"),
							elem_id.as_deref(),
							&mut anchor_to_chapter,
						);
						tag_stack.push("blockquote");
					},
					"cite" => {
						write_open_tag_with_id(
							&mut current_chapter,
							&mut pending_preamble,
							"blockquote",
							Some("cite"),
							elem_id.as_deref(),
							&mut anchor_to_chapter,
						);
						tag_stack.push("blockquote");
					},
					"text-author" => {
						let out =
							active_html_buf(&mut current_chapter, &mut pending_preamble);
						out.push_str(r#"<p class="text-author">"#);
						tag_stack.push("p");
					},
					"poem" => {
						write_open_tag_with_id(
							&mut current_chapter,
							&mut pending_preamble,
							"div",
							Some("poem"),
							elem_id.as_deref(),
							&mut anchor_to_chapter,
						);
						tag_stack.push("div");
					},
					"stanza" => {
						active_html_buf(&mut current_chapter, &mut pending_preamble)
							.push_str(r#"<div class="stanza">"#);
						tag_stack.push("div");
					},
					"v" => {
						active_html_buf(&mut current_chapter, &mut pending_preamble)
							.push_str(r#"<p class="verse">"#);
						tag_stack.push("p");
					},
					"table" => {
						active_html_buf(&mut current_chapter, &mut pending_preamble)
							.push_str("<table>");
						tag_stack.push("table");
					},
					"tr" => {
						active_html_buf(&mut current_chapter, &mut pending_preamble)
							.push_str("<tr>");
						tag_stack.push("tr");
					},
					"th" => {
						active_html_buf(&mut current_chapter, &mut pending_preamble)
							.push_str("<th>");
						tag_stack.push("th");
					},
					"td" => {
						active_html_buf(&mut current_chapter, &mut pending_preamble)
							.push_str("<td>");
						tag_stack.push("td");
					},
					"a" => {
						let href = get_attr_value(e, &reader, "href").unwrap_or_default();
						let link_type = get_attr_value(e, &reader, "type");
						let safe_href = sanitize_link_href(&href);
						let out =
							active_html_buf(&mut current_chapter, &mut pending_preamble);
						if link_type
							.as_deref()
							.is_some_and(|t| t.eq_ignore_ascii_case("note"))
						{
							out.push_str(&format!(
								r#"<a class="note-ref" href="{}">"#,
								escape_xml_attr(&safe_href)
							));
						} else {
							out.push_str(&format!(
								r#"<a href="{}">"#,
								escape_xml_attr(&safe_href)
							));
						}
						tag_stack.push("a");
					},
					"image" => {
						emit_image_tag(
							e,
							&reader,
							binary_path_by_id,
							active_html_buf(&mut current_chapter, &mut pending_preamble),
						);
					},
					"empty-line" => {
						active_html_buf(&mut current_chapter, &mut pending_preamble)
							.push_str(r#"<p class="empty-line">&#160;</p>"#);
					},
					_ => {},
				}
			},
			Ok(Event::Empty(ref e)) => {
				if !in_body {
					buf.clear();
					continue;
				}
				let local = local_name_lower(e.name().as_ref());
				match local.as_str() {
					"empty-line" => {
						active_html_buf(&mut current_chapter, &mut pending_preamble)
							.push_str(r#"<p class="empty-line">&#160;</p>"#);
					},
					"image" => {
						emit_image_tag(
							e,
							&reader,
							binary_path_by_id,
							active_html_buf(&mut current_chapter, &mut pending_preamble),
						);
					},
					_ => {},
				}
			},
			Ok(Event::Text(ref e)) => {
				if !in_body {
					buf.clear();
					continue;
				}
				if let Ok(text) = e.decode() {
					if in_title {
						title_text_buf.push_str(&text);
					}
					active_html_buf(&mut current_chapter, &mut pending_preamble)
						.push_str(&escape_xml_text(&text));
				}
			},
			Ok(Event::CData(ref e)) => {
				if !in_body {
					buf.clear();
					continue;
				}
				if let Ok(text) = e.decode() {
					if in_title {
						title_text_buf.push_str(&text);
					}
					active_html_buf(&mut current_chapter, &mut pending_preamble)
						.push_str(&escape_xml_text(&text));
				}
			},
			Ok(Event::GeneralRef(ref e)) => {
				if !in_body {
					buf.clear();
					continue;
				}
				if let Ok(reference) = e.decode() {
					let raw = format!("&{reference};");
					let decoded = unescape(&raw).map(|c| c.into_owned()).unwrap_or(raw);
					if in_title {
						title_text_buf.push_str(&decoded);
					}
					active_html_buf(&mut current_chapter, &mut pending_preamble)
						.push_str(&escape_xml_text(&decoded));
				}
			},
			Ok(Event::End(ref e)) => {
				let local = local_name_lower(e.name().as_ref());
				if !in_body {
					buf.clear();
					continue;
				}

				match local.as_str() {
					"body" => {
						if let Some(ch) = current_chapter.take() {
							if !ch.body_html.trim().is_empty() {
								if body_is_notes {
									toc_roots.push(TocNodeDraft {
										label: ch
											.title
											.clone()
											.unwrap_or_else(|| "Notes".to_string()),
										href: ch.package_path.clone(),
										children: Vec::new(),
									});
								}
								draft_chapters.push(ch);
							}
						} else if !pending_preamble.trim().is_empty() {
							chapter_counter += 1;
							let id = format!("section-{chapter_counter:04}");
							let package_path = format!("chapters/{id}.xhtml");
							let title = pending_preamble_title
								.take()
								.or_else(|| Some(format!("Chapter {chapter_counter}")));
							toc_roots.push(TocNodeDraft {
								label: title.clone().unwrap_or_else(|| {
									format!("Chapter {chapter_counter}")
								}),
								href: package_path.clone(),
								children: Vec::new(),
							});
							draft_chapters.push(DraftChapter {
								id,
								package_path,
								title,
								body_html: std::mem::take(&mut pending_preamble),
							});
						}
						in_body = false;
						body_is_notes = false;
					},
					"section" => {
						if let Some(ch) = current_chapter.as_mut() {
							ch.body_html.push_str("</section>");
						}
						if !body_is_notes {
							if let Some(mut node) = toc_stack.pop() {
								if node.label.is_empty() && section_depth == 1 {
									node.label = format!("Chapter {chapter_counter}");
								}
								if !node.label.is_empty() {
									if let Some(parent) = toc_stack.last_mut() {
										parent.children.push(node);
									} else {
										toc_roots.push(node);
									}
								}
							}
							if section_depth == 1 {
								if let Some(mut ch) = current_chapter.take() {
									if ch.title.is_none() {
										ch.title =
											Some(format!("Chapter {chapter_counter}"));
									}
									draft_chapters.push(ch);
								}
							}
						}
						section_depth = section_depth.saturating_sub(1);
					},
					"title" => {
						let out =
							active_html_buf(&mut current_chapter, &mut pending_preamble);
						out.push_str(&format!("</h{title_heading_level}>"));
						let captured = title_text_buf
							.split_whitespace()
							.collect::<Vec<_>>()
							.join(" ");
						if !captured.is_empty() {
							if let Some(top_toc) = toc_stack.last_mut() {
								if top_toc.label.is_empty() {
									top_toc.label = captured.clone();
								}
							}
							if let Some(ch) = current_chapter.as_mut() {
								if section_depth <= 1
									&& (ch.title.is_none() || body_is_notes)
								{
									ch.title = Some(captured);
								}
							} else if pending_preamble_title.is_none() {
								pending_preamble_title = Some(captured);
							}
						}
						in_title = false;
						title_text_buf.clear();
					},
					"subtitle" | "p" | "emphasis" | "strong" | "strikethrough"
					| "sub" | "sup" | "code" | "epigraph" | "cite" | "text-author"
					| "poem" | "stanza" | "v" | "table" | "tr" | "th" | "td" | "a" => {
						if let Some(tag) = tag_stack.pop() {
							active_html_buf(&mut current_chapter, &mut pending_preamble)
								.push_str(&format!("</{tag}>"));
						}
					},
					_ => {},
				}
			},
			Ok(Event::Eof) => break,
			Err(e) => return Err(MediaProcessorError::MetadataXml(e)),
			_ => {},
		}
		buf.clear();
	}

	Ok((draft_chapters, toc_roots, anchor_to_chapter))
}

fn active_html_buf<'a>(
	current_chapter: &'a mut Option<DraftChapter>,
	pending_preamble: &'a mut String,
) -> &'a mut String {
	match current_chapter.as_mut() {
		Some(ch) => &mut ch.body_html,
		None => pending_preamble,
	}
}

fn write_open_tag_with_id(
	current_chapter: &mut Option<DraftChapter>,
	pending_preamble: &mut String,
	tag: &str,
	class: Option<&str>,
	id: Option<&str>,
	anchor_to_chapter: &mut HashMap<String, String>,
) {
	if let (Some(elem_id), Some(ch)) = (id, current_chapter.as_ref()) {
		anchor_to_chapter.insert(elem_id.to_string(), ch.package_path.clone());
	}
	let out = active_html_buf(current_chapter, pending_preamble);
	out.push('<');
	out.push_str(tag);
	if let Some(cls) = class {
		out.push_str(&format!(r#" class="{}""#, escape_xml_attr(cls)));
	}
	if let Some(elem_id) = id {
		out.push_str(&format!(r#" id="{}""#, escape_xml_attr(elem_id)));
	}
	out.push('>');
}

fn emit_image_tag(
	e: &BytesStart<'_>,
	reader: &Reader<&[u8]>,
	binary_path_by_id: &HashMap<String, String>,
	out: &mut String,
) {
	let Some(href) = get_attr_value(e, reader, "href") else {
		return;
	};
	let bin_id = href.trim_start_matches('#').trim();
	let Some(res_path) = binary_path_by_id.get(bin_id) else {
		return;
	};
	let alt = get_attr_value(e, reader, "alt").unwrap_or_default();
	out.push_str(&format!(
		r#"<figure class="illustration"><img src="../{}" alt="{}"/></figure>"#,
		escape_xml_attr(res_path),
		escape_xml_attr(&alt),
	));
}

fn sanitize_link_href(raw: &str) -> String {
	let trimmed = raw.trim();
	if trimmed.starts_with('#') {
		return trimmed.to_string();
	}
	let lower = trimmed.to_ascii_lowercase();
	if lower.starts_with("http://")
		|| lower.starts_with("https://")
		|| lower.starts_with("mailto:")
	{
		return trimmed.to_string();
	}
	"#".to_string()
}

fn rewrite_internal_links(
	html: &str,
	current_chapter_path: &str,
	anchor_to_chapter: &HashMap<String, String>,
) -> String {
	let needle = r##"href="#"##;
	let mut result = String::with_capacity(html.len());
	let mut rest = html;

	while let Some(pos) = rest.find(needle) {
		result.push_str(&rest[..pos]);
		let after_prefix = &rest[pos + needle.len()..];
		let Some(end_quote) = after_prefix.find('"') else {
			result.push_str(needle);
			rest = after_prefix;
			break;
		};
		let target_id = &after_prefix[..end_quote];
		if let Some(target_chapter) = anchor_to_chapter.get(target_id) {
			if target_chapter == current_chapter_path {
				result.push_str(&format!(r##"href="#{target_id}""##));
			} else {
				let rel = target_chapter
					.strip_prefix("chapters/")
					.unwrap_or(target_chapter);
				result.push_str(&format!(
					r#"href="{}#{}""#,
					escape_xml_attr(rel),
					target_id
				));
			}
		} else {
			result.push_str(&format!(r##"href="#{target_id}""##));
		}
		rest = &after_prefix[end_quote + 1..];
	}
	result.push_str(rest);
	result
}

fn wrap_xhtml(title: &str, lang: &str, body_html: &str) -> String {
	format!(
		r#"<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml" xml:lang="{lang}">
<head>
<meta charset="utf-8"/>
<title>{title}</title>
<link rel="stylesheet" type="text/css" href="../{css}"/>
</head>
<body>
{body_html}
</body>
</html>"#,
		lang = escape_xml_attr(lang),
		title = escape_xml_text(title),
		css = FB2_STYLESHEET_PATH,
		body_html = body_html,
	)
}

fn escape_xml_text(input: &str) -> String {
	let mut out = String::with_capacity(input.len());
	for ch in input.chars() {
		match ch {
			'&' => out.push_str("&amp;"),
			'<' => out.push_str("&lt;"),
			'>' => out.push_str("&gt;"),
			_ => out.push(ch),
		}
	}
	out
}

fn escape_xml_attr(input: &str) -> String {
	let mut out = String::with_capacity(input.len());
	for ch in input.chars() {
		match ch {
			'&' => out.push_str("&amp;"),
			'<' => out.push_str("&lt;"),
			'>' => out.push_str("&gt;"),
			'"' => out.push_str("&quot;"),
			'\'' => out.push_str("&#39;"),
			_ => out.push(ch),
		}
	}
	out
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::io::{Cursor, Write};

	const SAMPLE_PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

	fn sample_fb2_xml() -> String {
		format!(
			r##"<?xml version="1.0" encoding="UTF-8"?>
<FictionBook xmlns="http://www.gribuser.ru/xml/fictionbook/2.0" xmlns:l="http://www.w3.org/1999/xlink">
  <description>
    <title-info>
      <genre>sf_space</genre>
      <genre>adventure</genre>
      <author>
        <first-name>Frank</first-name>
        <last-name>Herbert</last-name>
      </author>
      <book-title>Dune Sample</book-title>
      <annotation>
        <p>First paragraph of summary.</p>
        <p>Second paragraph of summary.</p>
      </annotation>
      <keywords>arrakis, spice; sci-fi</keywords>
      <date value="1965-08-01">1965</date>
      <coverpage><image l:href="#cover.png"/></coverpage>
      <lang>en</lang>
      <sequence name="Dune Chronicles" number="1"/>
    </title-info>
    <document-info>
      <id>fb2-test-uuid-001</id>
      <date value="2024-01-15">2024-01-15</date>
    </document-info>
    <publish-info>
      <publisher>Chilton Books</publisher>
      <year>1965</year>
      <isbn>978-0441172719</isbn>
    </publish-info>
  </description>
  <body>
    <section id="ch1">
      <title><p>Chapter One</p></title>
      <epigraph><p>A beginning is a delicate time.</p><text-author>Princess Irulan</text-author></epigraph>
      <p>Fear is the <emphasis>mind-killer</emphasis>. See footnote<a l:href="#n1" type="note">[1]</a>.</p>
      <section id="ch1-sub">
        <title><p>Subsection A</p></title>
        <p>The spice must flow on Arrakis.</p>
        <image l:href="#cover.png" alt="Desert"/>
      </section>
    </section>
    <section id="ch2">
      <title><p>Chapter Two</p></title>
      <poem><stanza><v>Sand and wind</v><v>Under twin moons</v></stanza></poem>
      <p>Dangerous link: <a l:href="javascript:alert(1)">click</a></p>
    </section>
  </body>
  <body name="notes">
    <title><p>Footnotes</p></title>
    <section id="n1">
      <title><p>1</p></title>
      <p>Litany Against Fear from the Bene Gesserit.</p>
    </section>
  </body>
  <binary id="cover.png" content-type="image/png">{SAMPLE_PNG_BASE64}</binary>
</FictionBook>"##
		)
	}

	fn write_fb2_zip(path: &Path, entry_name: &str, xml_bytes: &[u8]) {
		let file = File::create(path).expect("create fb2.zip");
		let mut zip = zip::ZipWriter::new(file);
		let options = zip::write::FileOptions::<()>::default();
		zip.start_file(entry_name, options).expect("start entry");
		zip.write_all(xml_bytes).expect("write xml");
		zip.finish().expect("finish zip");
	}

	#[test]
	fn parses_metadata_cover_and_publication_for_raw_fb2() {
		let temp = tempfile::tempdir().expect("tempdir");
		let path = temp.path().join("dune.fb2");
		std::fs::write(&path, sample_fb2_xml()).expect("write fb2");

		let config = StumpConfig::debug();
		let meta = Fb2Format
			.process_metadata(&path, OrganizationMode::Filesystem, &config)
			.expect("process_metadata")
			.expect("some metadata");
		assert_eq!(meta.title.as_deref(), Some("Dune Sample"));
		assert_eq!(
			meta.writers.as_deref(),
			Some(&["Frank Herbert".to_string()][..])
		);
		assert_eq!(meta.series.as_deref(), Some("Dune Chronicles"));
		assert_eq!(meta.number, Some(1.0));
		assert_eq!(meta.year, Some(1965));
		assert_eq!(meta.month, Some(8));
		assert_eq!(meta.day, Some(1));
		assert_eq!(meta.publisher.as_deref(), Some("Chilton Books"));
		assert_eq!(meta.identifier_isbn.as_deref(), Some("978-0441172719"));
		assert_eq!(meta.language.as_deref(), Some("en"));
		assert_eq!(
			meta.genres.as_deref(),
			Some(&["sf_space".to_string(), "adventure".to_string()][..])
		);
		assert_eq!(
			meta.tags.as_deref(),
			Some(
				&[
					"arrakis".to_string(),
					"spice".to_string(),
					"sci-fi".to_string()
				][..]
			)
		);
		assert!(meta.summary.as_deref().is_some_and(
			|s| s.contains("First paragraph") && s.contains("Second paragraph")
		));

		let cover_ct = Fb2Format
			.cover_content_type(&path, &config)
			.expect("cover_content_type");
		assert_eq!(cover_ct, Some(ContentType::PNG));

		let (ct, cover_bytes) = Fb2Format
			.extract_cover(&path, &config)
			.expect("extract_cover")
			.expect("cover present");
		assert_eq!(ct, ContentType::PNG);
		assert!(!cover_bytes.is_empty());

		let processed = Fb2Format
			.process(
				&path,
				&MediaProcessorOptions {
					generate_file_hashes: true,
					..Default::default()
				},
				&config,
			)
			.expect("process");
		assert!(processed.pages >= 3);
		assert!(processed.hash.is_some());
	}

	#[test]
	fn opens_fb2_zip_as_readium_publication_with_toc_resources_and_search() {
		let temp = tempfile::tempdir().expect("tempdir");
		let path = temp.path().join("dune.fb2.zip");
		write_fb2_zip(&path, "dune.fb2", sample_fb2_xml().as_bytes());

		let mut pub_handle = Fb2Format.open(&path).expect("open fb2.zip");
		let meta = pub_handle.metadata().expect("metadata");
		assert_eq!(meta.title.as_deref(), Some("Dune Sample"));
		assert_eq!(meta.authors, vec!["Frank Herbert"]);

		let spine = pub_handle.spine().expect("spine");
		// Cover + Chapter One + Chapter Two + Footnotes
		assert_eq!(spine.len(), 4);
		assert_eq!(
			spine[0].package_path.as_deref(),
			Some("chapters/cover.xhtml")
		);
		assert_eq!(
			spine[1].package_path.as_deref(),
			Some("chapters/section-0001.xhtml")
		);
		assert_eq!(
			spine[2].package_path.as_deref(),
			Some("chapters/section-0002.xhtml")
		);
		assert_eq!(
			spine[3].package_path.as_deref(),
			Some("chapters/notes.xhtml")
		);

		let toc = pub_handle.toc().expect("toc");
		assert_eq!(toc.len(), 3);
		assert_eq!(toc[0].label, "Chapter One");
		assert_eq!(toc[0].children.len(), 1);
		assert_eq!(toc[0].children[0].label, "Subsection A");
		assert_eq!(
			toc[0].children[0].href,
			"chapters/section-0001.xhtml#ch1-sub"
		);

		// Verify cross-chapter footnote link rewriting & XSS link neutralization
		let ch1 = pub_handle
			.read_resource("chapters/section-0001.xhtml")
			.expect("ch1");
		let ch1_str = String::from_utf8(ch1.bytes).expect("utf8");
		assert!(ch1_str.contains(r#"href="notes.xhtml#n1""#));
		assert!(ch1_str.contains(r#"src="../images/cover.png""#));

		let ch2 = pub_handle
			.read_resource("chapters/section-0002.xhtml")
			.expect("ch2");
		let ch2_str = String::from_utf8(ch2.bytes).expect("utf8");
		assert!(!ch2_str.contains("javascript:"));

		// Verify cover image resource & stylesheet
		let img = pub_handle
			.read_resource("images/cover.png")
			.expect("cover img");
		assert_eq!(img.media_type, "image/png");
		let css = pub_handle.read_resource(FB2_STYLESHEET_PATH).expect("css");
		assert_eq!(css.media_type, "text/css");

		// Verify whole-book search over FB2 publication
		let cancel = CancellationToken::new();
		let search_res = crate::readium::search::search_open_publication(
			pub_handle.as_mut(),
			"https://stump.local/api/v2/epub/fb2-1",
			crate::readium::EpubSearchOptions::new("mind-killer"),
			&cancel,
		)
		.expect("search");
		assert_eq!(search_res.results.len(), 1);
		assert_eq!(search_res.results[0].spine_index, 1);
		assert!(search_res.results[0].excerpt.contains("mind-killer"));
	}

	#[test]
	fn decodes_windows_1251_fb2() {
		let xml_utf8 = r#"<?xml version="1.0" encoding="windows-1251"?>
<FictionBook xmlns="http://www.gribuser.ru/xml/fictionbook/2.0">
  <description>
    <title-info>
      <author><first-name>Фёдор</first-name><last-name>Достоевский</last-name></author>
      <book-title>Преступление и наказание</book-title>
      <lang>ru</lang>
    </title-info>
  </description>
  <body>
    <section>
      <title><p>Часть первая</p></title>
      <p>В начале июля, в чрезвычайно жаркое время.</p>
    </section>
  </body>
</FictionBook>"#;
		let (encoded, _, had_errors) = encoding_rs::WINDOWS_1251.encode(xml_utf8);
		assert!(!had_errors);

		let temp = tempfile::tempdir().expect("tempdir");
		let path = temp.path().join("crime.fb2");
		std::fs::write(&path, &encoded).expect("write cp1251 fb2");

		let meta = Fb2Format
			.process_metadata(&path, OrganizationMode::Filesystem, &StumpConfig::debug())
			.expect("process_metadata")
			.expect("metadata");
		assert_eq!(meta.title.as_deref(), Some("Преступление и наказание"));
		assert_eq!(
			meta.writers.as_deref(),
			Some(&["Фёдор Достоевский".to_string()][..])
		);
	}

	#[test]
	fn upload_validation_accepts_valid_fb2_and_fb2_zip_and_rejects_disguised_files() {
		let xml = sample_fb2_xml();
		let mut raw_reader = Cursor::new(xml.as_bytes().to_vec());
		assert!(
			Fb2Format
				.validate_upload("book.fb2", &mut raw_reader)
				.is_ok()
		);

		// UTF-8 BOM + <FictionBook> without <?xml> declaration must also be accepted
		let mut bom_xml = vec![0xEF, 0xBB, 0xBF];
		bom_xml.extend_from_slice(
			b"<FictionBook><body><section><p>Hi</p></section></body></FictionBook>",
		);
		let mut bom_reader = Cursor::new(bom_xml);
		assert!(
			Fb2Format
				.validate_upload("bom.fb2", &mut bom_reader)
				.is_ok()
		);

		// Valid .fb2.zip
		let temp = tempfile::tempdir().expect("tempdir");
		let zip_path = temp.path().join("book.fb2.zip");
		write_fb2_zip(&zip_path, "book.fb2", xml.as_bytes());
		let zip_bytes = std::fs::read(&zip_path).expect("read zip");
		let mut zip_reader = Cursor::new(zip_bytes);
		assert!(
			Fb2Format
				.validate_upload("book.fb2.zip", &mut zip_reader)
				.is_ok()
		);

		// Reject a PNG disguised as .fb2
		let png = BASE64_STANDARD.decode(SAMPLE_PNG_BASE64).expect("png");
		let mut png_reader = Cursor::new(png);
		assert!(
			Fb2Format
				.validate_upload("fake.fb2", &mut png_reader)
				.is_err()
		);

		// Reject arbitrary non-FB2 XML (e.g., SVG) renamed to .fb2
		let mut svg_reader = Cursor::new(b"<?xml version=\"1.0\"?><svg/>".to_vec());
		assert!(
			Fb2Format
				.validate_upload("vector.fb2", &mut svg_reader)
				.is_err()
		);

		// Reject a ZIP without any .fb2 entry disguised as .fb2.zip
		let bad_zip_path = temp.path().join("bad.fb2.zip");
		write_fb2_zip(&bad_zip_path, "readme.txt", b"not an fb2");
		let bad_zip_bytes = std::fs::read(&bad_zip_path).expect("read bad zip");
		let mut bad_zip_reader = Cursor::new(bad_zip_bytes);
		assert!(
			Fb2Format
				.validate_upload("bad.fb2.zip", &mut bad_zip_reader)
				.is_err()
		);
	}
}
