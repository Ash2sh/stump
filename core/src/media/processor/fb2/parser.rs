use std::{
	collections::HashSet,
	fs::File,
	io::{BufReader, Read, Seek},
	path::Path,
};

use base64::{Engine as _, engine::general_purpose};
use encoding_rs::{Encoding, UTF_8};
use quick_xml::{
	Reader,
	escape::unescape,
	events::{BytesStart, Event},
	name::QName,
};
use zip::ZipArchive;

use crate::{
	fs_utils::{ContentType, is_fb2_zip_path},
	media::processor::error::MediaProcessorError,
	metadata::{ProcessedMediaMetadata, utils::parse_pdf_date},
};

/// Maximum uncompressed FB2 XML payload we will load into memory (128 MiB).
pub const MAX_FB2_BYTES: usize = 128 * 1024 * 1024;
const MAX_VALIDATION_PEEK_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Default)]
pub struct Fb2Metadata {
	pub title: Option<String>,
	pub authors: Vec<String>,
	pub genres: Vec<String>,
	pub annotation: Option<String>,
	pub language: Option<String>,
	pub year: Option<i32>,
	pub month: Option<i32>,
	pub day: Option<i32>,
	pub sequence_name: Option<String>,
	pub sequence_number: Option<f64>,
	pub publisher: Option<String>,
	pub isbn: Option<String>,
	pub document_id: Option<String>,
	pub tags: Vec<String>,
	pub cover_id: Option<String>,
}

impl Fb2Metadata {
	pub fn into_processed_metadata(&self) -> ProcessedMediaMetadata {
		ProcessedMediaMetadata {
			format: Some("FB2".to_string()),
			title: self.title.clone(),
			series: self.sequence_name.clone(),
			number: self.sequence_number,
			summary: self.annotation.clone(),
			genres: (!self.genres.is_empty()).then(|| self.genres.clone()),
			tags: (!self.tags.is_empty()).then(|| self.tags.clone()),
			language: self.language.clone(),
			year: self.year,
			month: self.month,
			day: self.day,
			identifier_isbn: self.isbn.clone(),
			identifier_uuid: self.document_id.clone(),
			writers: (!self.authors.is_empty()).then(|| self.authors.clone()),
			publisher: self.publisher.clone(),
			..Default::default()
		}
	}

	pub fn formatted_published_date(&self) -> Option<String> {
		match (self.year, self.month, self.day) {
			(Some(y), Some(m), Some(d)) => Some(format!("{y:04}-{m:02}-{d:02}")),
			(Some(y), Some(m), None) => Some(format!("{y:04}-{m:02}")),
			(Some(y), None, None) => Some(format!("{y:04}")),
			_ => None,
		}
	}
}

#[derive(Debug, Clone)]
pub struct Fb2Binary {
	pub id: String,
	pub safe_path: String,
	pub content_type: ContentType,
	pub mime: String,
	pub data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub enum Fb2Inline {
	Text(String),
	Emphasis(Vec<Fb2Inline>),
	Strong(Vec<Fb2Inline>),
	Strikethrough(Vec<Fb2Inline>),
	Sub(Vec<Fb2Inline>),
	Sup(Vec<Fb2Inline>),
	Code(Vec<Fb2Inline>),
	Link {
		href: String,
		link_type: Option<String>,
		children: Vec<Fb2Inline>,
	},
	Image {
		target_id: String,
		alt: Option<String>,
		title: Option<String>,
	},
}

#[derive(Debug, Clone)]
pub struct Fb2TableCell {
	pub is_header: bool,
	pub colspan: Option<String>,
	pub rowspan: Option<String>,
	pub align: Option<String>,
	pub inlines: Vec<Fb2Inline>,
}

#[derive(Debug, Clone)]
pub enum Fb2Block {
	Paragraph {
		id: Option<String>,
		inlines: Vec<Fb2Inline>,
	},
	Subtitle {
		id: Option<String>,
		inlines: Vec<Fb2Inline>,
	},
	EmptyLine,
	Image {
		target_id: String,
		alt: Option<String>,
		title: Option<String>,
	},
	Poem {
		id: Option<String>,
		title: Vec<Fb2Block>,
		epigraphs: Vec<Fb2Block>,
		stanzas: Vec<Fb2Stanza>,
		text_authors: Vec<Vec<Fb2Inline>>,
		date: Option<String>,
	},
	Cite {
		id: Option<String>,
		blocks: Vec<Fb2Block>,
		text_authors: Vec<Vec<Fb2Inline>>,
	},
	Epigraph {
		id: Option<String>,
		blocks: Vec<Fb2Block>,
		text_authors: Vec<Vec<Fb2Inline>>,
	},
	Table {
		id: Option<String>,
		rows: Vec<Vec<Fb2TableCell>>,
	},
}

#[derive(Debug, Clone)]
pub struct Fb2Stanza {
	pub title: Vec<Fb2Block>,
	pub subtitle: Option<Vec<Fb2Inline>>,
	pub lines: Vec<Vec<Fb2Inline>>,
}

#[derive(Debug, Clone)]
pub enum Fb2Node {
	Block(Fb2Block),
	Section(Fb2Section),
}

#[derive(Debug, Clone, Default)]
pub struct Fb2Section {
	pub id: Option<String>,
	pub title_text: Option<String>,
	pub title_blocks: Vec<Fb2Block>,
	pub epigraphs: Vec<Fb2Block>,
	pub cover_image: Option<Fb2Block>,
	pub content: Vec<Fb2Node>,
}

#[derive(Debug, Clone, Default)]
pub struct Fb2Body {
	pub name: Option<String>,
	pub title_blocks: Vec<Fb2Block>,
	pub epigraphs: Vec<Fb2Block>,
	pub cover_image: Option<Fb2Block>,
	pub sections: Vec<Fb2Section>,
	pub loose_blocks: Vec<Fb2Block>,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedFb2 {
	pub metadata: Fb2Metadata,
	pub bodies: Vec<Fb2Body>,
	pub binaries: Vec<Fb2Binary>,
}

/// Decode FB2 XML bytes to UTF-8, respecting BOM and XML declaration encoding.
pub(crate) fn decode_fb2_xml_bytes(bytes: &[u8]) -> Result<String, MediaProcessorError> {
	if let Some((encoding, bom_len)) = Encoding::for_bom(bytes) {
		let (decoded, _, _) = encoding.decode(&bytes[bom_len..]);
		return Ok(decoded.into_owned());
	}

	let encoding = detect_xml_prolog_encoding(bytes).unwrap_or(UTF_8);
	let (decoded, _, _) = encoding.decode(bytes);
	Ok(decoded.into_owned())
}

fn detect_xml_prolog_encoding(bytes: &[u8]) -> Option<&'static Encoding> {
	let head = &bytes[..bytes.len().min(512)];
	let head_str = String::from_utf8_lossy(head);
	let xml_start = head_str.find("<?xml")?;
	let rest = &head_str[xml_start..];
	let xml_end = rest.find("?>")?;
	let prolog = &rest[..xml_end];

	let enc_idx = prolog.to_ascii_lowercase().find("encoding")?;
	let after_key = prolog[enc_idx + "encoding".len()..].trim_start();
	let after_eq = after_key.strip_prefix('=')?.trim_start();
	let quote = after_eq.chars().next()?;
	if quote != '"' && quote != '\'' {
		return None;
	}
	let value = after_eq[1..].split(quote).next()?.trim();
	Encoding::for_label(value.as_bytes())
}

/// Validate that raw bytes appear to be a genuine FictionBook XML file.
pub fn validate_fb2_bytes(bytes: &[u8]) -> Result<(), String> {
	if bytes.is_empty() {
		return Err("FB2 file is empty".to_string());
	}

	if let Some(kind) = infer::get(bytes) {
		if !matches!(kind.mime_type(), "text/xml" | "application/xml") {
			return Err(format!(
				"Invalid FB2 content: inferred disallowed type {}",
				kind.mime_type()
			));
		}
	}

	let peek = &bytes[..bytes.len().min(MAX_VALIDATION_PEEK_BYTES)];
	let decoded = decode_fb2_xml_bytes(peek).map_err(|e| e.to_string())?;
	let lower = decoded
		.trim_start_matches('\u{feff}')
		.trim_start()
		.to_ascii_lowercase();

	if lower.contains("<fictionbook") || lower.contains(":fictionbook") {
		Ok(())
	} else {
		Err("File does not contain a <FictionBook> root element".to_string())
	}
}

/// Validate that a `.fb2.zip` archive contains a valid `.fb2` file.
pub fn validate_fb2_zip_reader<R: Read + Seek>(reader: R) -> Result<(), String> {
	let mut archive =
		ZipArchive::new(reader).map_err(|e| format!("Invalid zip archive: {e}"))?;
	let fb2_idx = find_fb2_entry_index(&mut archive).map_err(|e| e.to_string())?;
	let mut entry = archive
		.by_index(fb2_idx)
		.map_err(|e| format!("Failed to read zip entry: {e}"))?;

	let mut buf = Vec::new();
	(&mut entry)
		.take(MAX_VALIDATION_PEEK_BYTES as u64)
		.read_to_end(&mut buf)
		.map_err(|e| format!("Failed to read FB2 entry from zip: {e}"))?;

	validate_fb2_bytes(&buf)
}

fn find_fb2_entry_index<R: Read + Seek>(
	archive: &mut ZipArchive<R>,
) -> Result<usize, MediaProcessorError> {
	for i in 0..archive.len() {
		let entry = archive.by_index(i)?;
		if entry.is_dir() {
			continue;
		}
		let Some(enclosed) = entry.enclosed_name() else {
			continue;
		};
		let path_str = enclosed.to_string_lossy();
		if path_str.starts_with("__MACOSX/") || path_str.starts_with("__MACOSX\\") {
			continue;
		}
		if enclosed
			.extension()
			.and_then(|e| e.to_str())
			.is_some_and(|ext| ext.eq_ignore_ascii_case("fb2"))
		{
			return Ok(i);
		}
	}

	Err(MediaProcessorError::Fb2Read(
		"No .fb2 entry found inside .fb2.zip archive".to_string(),
	))
}

pub(crate) fn read_fb2_xml_string(path: &Path) -> Result<String, MediaProcessorError> {
	let raw = if is_fb2_zip_path(path) {
		let file = File::open(path)?;
		let mut archive = ZipArchive::new(BufReader::new(file))?;
		let idx = find_fb2_entry_index(&mut archive)?;
		let mut entry = archive.by_index(idx)?;
		if entry.size() > MAX_FB2_BYTES as u64 {
			return Err(MediaProcessorError::Fb2Read(format!(
				"FB2 entry exceeds maximum size of {MAX_FB2_BYTES} bytes"
			)));
		}
		let mut buf = Vec::with_capacity((entry.size() as usize).min(1024 * 1024));
		(&mut entry)
			.take((MAX_FB2_BYTES + 1) as u64)
			.read_to_end(&mut buf)?;
		buf
	} else {
		let file = File::open(path)?;
		let len = file.metadata().map(|m| m.len()).unwrap_or(0);
		if len > MAX_FB2_BYTES as u64 {
			return Err(MediaProcessorError::Fb2Read(format!(
				"FB2 file exceeds maximum size of {MAX_FB2_BYTES} bytes"
			)));
		}
		let mut buf = Vec::with_capacity((len as usize).min(1024 * 1024));
		BufReader::new(file)
			.take((MAX_FB2_BYTES + 1) as u64)
			.read_to_end(&mut buf)?;
		buf
	};

	if raw.len() > MAX_FB2_BYTES {
		return Err(MediaProcessorError::Fb2Read(format!(
			"FB2 content exceeds maximum size of {MAX_FB2_BYTES} bytes"
		)));
	}

	decode_fb2_xml_bytes(&raw)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DescSection {
	None,
	TitleInfo,
	PublishInfo,
	DocumentInfo,
}

#[derive(Debug, Default)]
struct AuthorBuilder {
	first: String,
	middle: String,
	last: String,
	nickname: String,
}

impl AuthorBuilder {
	fn build(self) -> Option<String> {
		let parts: Vec<&str> = [self.first.trim(), self.middle.trim(), self.last.trim()]
			.into_iter()
			.filter(|s| !s.is_empty())
			.collect();

		if !parts.is_empty() {
			Some(parts.join(" "))
		} else {
			let nick = self.nickname.trim();
			(!nick.is_empty()).then(|| nick.to_string())
		}
	}
}

enum BlockContainer {
	Section(Fb2Section),
	Title(Vec<Fb2Block>),
	Epigraph {
		id: Option<String>,
		blocks: Vec<Fb2Block>,
		text_authors: Vec<Vec<Fb2Inline>>,
	},
	Cite {
		id: Option<String>,
		blocks: Vec<Fb2Block>,
		text_authors: Vec<Vec<Fb2Inline>>,
	},
	Poem {
		id: Option<String>,
		title: Vec<Fb2Block>,
		epigraphs: Vec<Fb2Block>,
		stanzas: Vec<Fb2Stanza>,
		text_authors: Vec<Vec<Fb2Inline>>,
		date: Option<String>,
	},
	Stanza {
		title: Vec<Fb2Block>,
		subtitle: Option<Vec<Fb2Inline>>,
		lines: Vec<Vec<Fb2Inline>>,
	},
	Table {
		id: Option<String>,
		rows: Vec<Vec<Fb2TableCell>>,
	},
	TableRow(Vec<Fb2TableCell>),
}

#[derive(Clone, Copy)]
enum InlineKind {
	Emphasis,
	Strong,
	Strikethrough,
	Sub,
	Sup,
	Code,
	Link,
}

struct InlineFrame {
	tag: String,
	kind: InlineKind,
	href: Option<String>,
	link_type: Option<String>,
	children: Vec<Fb2Inline>,
}

struct ActiveLeaf {
	tag: String,
	id: Option<String>,
	is_header: bool,
	colspan: Option<String>,
	rowspan: Option<String>,
	align: Option<String>,
	inlines: Vec<Fb2Inline>,
	inline_stack: Vec<InlineFrame>,
}

impl ActiveLeaf {
	fn new(tag: &str, e: &BytesStart<'_>) -> Self {
		Self {
			tag: tag.to_string(),
			id: attr_by_local(e, b"id"),
			is_header: tag == "th",
			colspan: attr_by_local(e, b"colspan"),
			rowspan: attr_by_local(e, b"rowspan"),
			align: attr_by_local(e, b"align"),
			inlines: Vec::new(),
			inline_stack: Vec::new(),
		}
	}

	fn push_text(&mut self, text: &str) {
		if text.is_empty() {
			return;
		}
		if let Some(frame) = self.inline_stack.last_mut() {
			push_inline_text(&mut frame.children, text);
		} else {
			push_inline_text(&mut self.inlines, text);
		}
	}

	fn push_inline(&mut self, item: Fb2Inline) {
		if let Some(frame) = self.inline_stack.last_mut() {
			frame.children.push(item);
		} else {
			self.inlines.push(item);
		}
	}

	fn start_inline(&mut self, tag: &str, e: &BytesStart<'_>) -> bool {
		let kind = match tag {
			"emphasis" | "i" | "em" => InlineKind::Emphasis,
			"strong" | "b" => InlineKind::Strong,
			"strikethrough" | "s" | "del" => InlineKind::Strikethrough,
			"sub" => InlineKind::Sub,
			"sup" => InlineKind::Sup,
			"code" => InlineKind::Code,
			"a" => InlineKind::Link,
			_ => return false,
		};

		self.inline_stack.push(InlineFrame {
			tag: tag.to_string(),
			kind,
			href: attr_by_local(e, b"href"),
			link_type: attr_by_local(e, b"type"),
			children: Vec::new(),
		});
		true
	}

	fn pop_frame(&mut self, frame: InlineFrame) {
		let node = match frame.kind {
			InlineKind::Emphasis => Fb2Inline::Emphasis(frame.children),
			InlineKind::Strong => Fb2Inline::Strong(frame.children),
			InlineKind::Strikethrough => Fb2Inline::Strikethrough(frame.children),
			InlineKind::Sub => Fb2Inline::Sub(frame.children),
			InlineKind::Sup => Fb2Inline::Sup(frame.children),
			InlineKind::Code => Fb2Inline::Code(frame.children),
			InlineKind::Link => Fb2Inline::Link {
				href: frame.href.unwrap_or_default(),
				link_type: frame.link_type,
				children: frame.children,
			},
		};
		self.push_inline(node);
	}

	fn end_inline(&mut self, closing_tag: &str) {
		if self
			.inline_stack
			.last()
			.is_some_and(|frame| frame.tag == closing_tag)
		{
			if let Some(frame) = self.inline_stack.pop() {
				self.pop_frame(frame);
			}
		}
	}

	fn finish_all_inlines(mut self) -> Vec<Fb2Inline> {
		while let Some(frame) = self.inline_stack.pop() {
			self.pop_frame(frame);
		}
		self.inlines
	}
}

fn push_inline_text(target: &mut Vec<Fb2Inline>, text: &str) {
	if let Some(Fb2Inline::Text(existing)) = target.last_mut() {
		existing.push_str(text);
	} else {
		target.push(Fb2Inline::Text(text.to_string()));
	}
}

struct ActiveBinary {
	id: String,
	mime: String,
	base64_data: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TopMode {
	Root,
	Description,
	Body,
	Binary,
}

/// Parse an FB2 XML document string into structured metadata, bodies, and binaries.
pub fn parse_fb2_xml(xml: &str) -> Result<ParsedFb2, MediaProcessorError> {
	let mut reader = Reader::from_str(xml);
	reader.config_mut().trim_text(false);

	let mut parsed = ParsedFb2::default();
	let mut seen_binary_paths = HashSet::new();

	let mut mode = TopMode::Root;
	let mut saw_fictionbook = false;

	// Description state
	let mut desc_section = DescSection::None;
	let mut desc_tag_stack: Vec<String> = Vec::new();
	let mut desc_text_buf = String::new();
	let mut current_author: Option<AuthorBuilder> = None;
	let mut annotation_paras: Vec<String> = Vec::new();
	let mut annotation_para_buf = String::new();
	let mut in_annotation = false;
	let mut in_coverpage = false;

	// Body state
	let mut current_body: Option<Fb2Body> = None;
	let mut container_stack: Vec<BlockContainer> = Vec::new();
	let mut active_leaf: Option<ActiveLeaf> = None;

	// Binary state
	let mut active_binary: Option<ActiveBinary> = None;

	let mut buf = Vec::new();

	loop {
		match reader.read_event_into(&mut buf) {
			Ok(Event::Start(ref e)) => {
				let tag = local_name_str(e.name());
				match mode {
					TopMode::Root => {
						if tag == "fictionbook" {
							saw_fictionbook = true;
						} else if tag == "description" {
							mode = TopMode::Description;
						} else if tag == "body" {
							mode = TopMode::Body;
							current_body = Some(Fb2Body {
								name: attr_by_local(e, b"name"),
								..Default::default()
							});
						} else if tag == "binary" {
							mode = TopMode::Binary;
							active_binary = Some(ActiveBinary {
								id: attr_by_local(e, b"id").unwrap_or_default(),
								mime: attr_by_local(e, b"content-type")
									.unwrap_or_default(),
								base64_data: String::new(),
							});
						}
					},
					TopMode::Description => {
						desc_tag_stack.push(tag.clone());
						match tag.as_str() {
							"title-info" => desc_section = DescSection::TitleInfo,
							"publish-info" => desc_section = DescSection::PublishInfo,
							"document-info" => desc_section = DescSection::DocumentInfo,
							"author" if desc_section == DescSection::TitleInfo => {
								current_author = Some(AuthorBuilder::default());
							},
							"annotation" if desc_section == DescSection::TitleInfo => {
								in_annotation = true;
							},
							"p" | "v" | "subtitle" if in_annotation => {
								annotation_para_buf.clear();
							},
							"coverpage" if desc_section == DescSection::TitleInfo => {
								in_coverpage = true;
							},
							"image"
								if in_coverpage && parsed.metadata.cover_id.is_none() =>
							{
								if let Some(href) = attr_by_local(e, b"href") {
									let id = href.trim_start_matches('#').to_string();
									if !id.is_empty() {
										parsed.metadata.cover_id = Some(id);
									}
								}
							},
							"date" if desc_section == DescSection::TitleInfo => {
								if let Some(val) = attr_by_local(e, b"value") {
									apply_date_to_metadata(&mut parsed.metadata, &val);
								}
								desc_text_buf.clear();
							},
							"sequence" if desc_section == DescSection::TitleInfo => {
								if parsed.metadata.sequence_name.is_none() {
									if let Some(name) = attr_by_local(e, b"name") {
										let trimmed = name.trim();
										if !trimmed.is_empty() {
											parsed.metadata.sequence_name =
												Some(trimmed.to_string());
										}
									}
									if let Some(num) = attr_by_local(e, b"number") {
										parsed.metadata.sequence_number =
											num.trim().parse::<f64>().ok();
									}
								}
							},
							_ => {
								desc_text_buf.clear();
							},
						}
					},
					TopMode::Body => {
						handle_body_start(
							&tag,
							e,
							&mut current_body,
							&mut container_stack,
							&mut active_leaf,
						);
					},
					TopMode::Binary => {},
				}
			},
			Ok(Event::Empty(ref e)) => {
				let tag = local_name_str(e.name());
				match mode {
					TopMode::Root => {
						if tag == "fictionbook" {
							saw_fictionbook = true;
						}
					},
					TopMode::Description => match tag.as_str() {
						"image" if in_coverpage && parsed.metadata.cover_id.is_none() => {
							if let Some(href) = attr_by_local(e, b"href") {
								let id = href.trim_start_matches('#').to_string();
								if !id.is_empty() {
									parsed.metadata.cover_id = Some(id);
								}
							}
						},
						"sequence" if desc_section == DescSection::TitleInfo => {
							if parsed.metadata.sequence_name.is_none() {
								if let Some(name) = attr_by_local(e, b"name") {
									let trimmed = name.trim();
									if !trimmed.is_empty() {
										parsed.metadata.sequence_name =
											Some(trimmed.to_string());
									}
								}
								if let Some(num) = attr_by_local(e, b"number") {
									parsed.metadata.sequence_number =
										num.trim().parse::<f64>().ok();
								}
							}
						},
						"date" if desc_section == DescSection::TitleInfo => {
							if let Some(val) = attr_by_local(e, b"value") {
								apply_date_to_metadata(&mut parsed.metadata, &val);
							}
						},
						_ => {},
					},
					TopMode::Body => {
						handle_body_empty(
							&tag,
							e,
							&mut current_body,
							&mut container_stack,
							&mut active_leaf,
						);
					},
					TopMode::Binary => {},
				}
			},
			Ok(Event::End(ref e)) => {
				let tag = local_name_str(e.name());
				match mode {
					TopMode::Root => {},
					TopMode::Description => {
						desc_tag_stack.pop();
						match tag.as_str() {
							"description" => {
								if !annotation_paras.is_empty() {
									parsed.metadata.annotation =
										Some(annotation_paras.join("\n\n"));
								}
								mode = TopMode::Root;
								desc_section = DescSection::None;
							},
							"title-info" | "publish-info" | "document-info" => {
								desc_section = DescSection::None;
							},
							"author" if desc_section == DescSection::TitleInfo => {
								if let Some(author) = current_author.take() {
									if let Some(full) = author.build() {
										parsed.metadata.authors.push(full);
									}
								}
							},
							"first-name" | "middle-name" | "last-name" | "nickname" => {
								if let Some(author) = current_author.as_mut() {
									let val = desc_text_buf.trim().to_string();
									match tag.as_str() {
										"first-name" => author.first = val,
										"middle-name" => author.middle = val,
										"last-name" => author.last = val,
										"nickname" => author.nickname = val,
										_ => {},
									}
								}
							},
							"annotation" if in_annotation => {
								in_annotation = false;
							},
							"p" | "v" | "subtitle" if in_annotation => {
								let cleaned =
									normalize_inline_space(&annotation_para_buf);
								if !cleaned.is_empty() {
									annotation_paras.push(cleaned);
								}
								annotation_para_buf.clear();
							},
							"coverpage" => in_coverpage = false,
							"book-title" if desc_section == DescSection::TitleInfo => {
								let val = desc_text_buf.trim().to_string();
								if !val.is_empty() && parsed.metadata.title.is_none() {
									parsed.metadata.title = Some(val);
								}
							},
							"genre" if desc_section == DescSection::TitleInfo => {
								let val = desc_text_buf.trim().to_string();
								if !val.is_empty() {
									parsed.metadata.genres.push(val);
								}
							},
							"keywords" if desc_section == DescSection::TitleInfo => {
								for kw in desc_text_buf.split([',', ';']) {
									let trimmed = kw.trim();
									if !trimmed.is_empty() {
										parsed.metadata.tags.push(trimmed.to_string());
									}
								}
							},
							"lang" if desc_section == DescSection::TitleInfo => {
								let val = desc_text_buf.trim().to_string();
								if !val.is_empty() && parsed.metadata.language.is_none() {
									parsed.metadata.language = Some(val);
								}
							},
							"date" if desc_section == DescSection::TitleInfo => {
								if parsed.metadata.year.is_none() {
									let val = desc_text_buf.trim();
									if !val.is_empty() {
										apply_date_to_metadata(&mut parsed.metadata, val);
									}
								}
							},
							"publisher" if desc_section == DescSection::PublishInfo => {
								let val = desc_text_buf.trim().to_string();
								if !val.is_empty() && parsed.metadata.publisher.is_none()
								{
									parsed.metadata.publisher = Some(val);
								}
							},
							"year" if desc_section == DescSection::PublishInfo => {
								if parsed.metadata.year.is_none() {
									if let Ok(y) = desc_text_buf.trim().parse::<i32>() {
										parsed.metadata.year = Some(y);
									}
								}
							},
							"isbn" if desc_section == DescSection::PublishInfo => {
								let val = desc_text_buf.trim().to_string();
								if !val.is_empty() && parsed.metadata.isbn.is_none() {
									parsed.metadata.isbn = Some(val);
								}
							},
							"id" if desc_section == DescSection::DocumentInfo => {
								let val = desc_text_buf.trim().to_string();
								if !val.is_empty()
									&& parsed.metadata.document_id.is_none()
								{
									parsed.metadata.document_id = Some(val);
								}
							},
							_ => {},
						}
						desc_text_buf.clear();
					},
					TopMode::Body => {
						if tag == "body"
							&& container_stack.is_empty()
							&& active_leaf.is_none()
						{
							if let Some(body) = current_body.take() {
								parsed.bodies.push(body);
							}
							mode = TopMode::Root;
						} else {
							handle_body_end(
								&tag,
								&mut current_body,
								&mut container_stack,
								&mut active_leaf,
							);
						}
					},
					TopMode::Binary => {
						if tag == "binary" {
							if let Some(bin) = active_binary.take() {
								if let Some(decoded) =
									decode_fb2_binary(bin, &mut seen_binary_paths)
								{
									parsed.binaries.push(decoded);
								}
							}
							mode = TopMode::Root;
						}
					},
				}
			},
			Ok(Event::Text(ref e)) => {
				let raw = String::from_utf8_lossy(e.as_ref());
				let text = unescape(&raw)
					.map(|c| c.into_owned())
					.unwrap_or_else(|_| raw.into_owned());
				dispatch_text(
					mode,
					&text,
					in_annotation,
					&mut desc_text_buf,
					&mut annotation_para_buf,
					&mut active_leaf,
					&mut active_binary,
				);
			},
			Ok(Event::GeneralRef(ref e)) => {
				if let Ok(name) = std::str::from_utf8(e.as_ref()) {
					if let Some(resolved) = resolve_xml_entity(name) {
						dispatch_text(
							mode,
							&resolved,
							in_annotation,
							&mut desc_text_buf,
							&mut annotation_para_buf,
							&mut active_leaf,
							&mut active_binary,
						);
					}
				}
			},
			Ok(Event::CData(ref e)) => {
				let text = String::from_utf8_lossy(e.as_ref());
				dispatch_text(
					mode,
					&text,
					in_annotation,
					&mut desc_text_buf,
					&mut annotation_para_buf,
					&mut active_leaf,
					&mut active_binary,
				);
			},
			Ok(Event::Eof) => break,
			Err(err) => {
				return Err(MediaProcessorError::Fb2Read(format!(
					"XML parse error in FB2 document: {err}"
				)));
			},
			_ => {},
		}
		buf.clear();
	}

	if !saw_fictionbook {
		return Err(MediaProcessorError::Fb2Read(
			"Document is missing <FictionBook> root element".to_string(),
		));
	}

	Ok(parsed)
}

fn dispatch_text(
	mode: TopMode,
	text: &str,
	in_annotation: bool,
	desc_text_buf: &mut String,
	annotation_para_buf: &mut String,
	active_leaf: &mut Option<ActiveLeaf>,
	active_binary: &mut Option<ActiveBinary>,
) {
	match mode {
		TopMode::Description => {
			if in_annotation {
				annotation_para_buf.push_str(text);
			} else {
				desc_text_buf.push_str(text);
			}
		},
		TopMode::Body => {
			if let Some(leaf) = active_leaf.as_mut() {
				leaf.push_text(text);
			}
		},
		TopMode::Binary => {
			if let Some(bin) = active_binary.as_mut() {
				bin.base64_data.push_str(text);
			}
		},
		TopMode::Root => {},
	}
}

fn handle_body_start(
	tag: &str,
	e: &BytesStart<'_>,
	current_body: &mut Option<Fb2Body>,
	stack: &mut Vec<BlockContainer>,
	active_leaf: &mut Option<ActiveLeaf>,
) {
	if let Some(leaf) = active_leaf.as_mut() {
		if tag == "image" {
			if let Some(target_id) = image_target_id(e) {
				leaf.push_inline(Fb2Inline::Image {
					target_id,
					alt: attr_by_local(e, b"alt"),
					title: attr_by_local(e, b"title"),
				});
			}
			return;
		}
		leaf.start_inline(tag, e);
		return;
	}

	match tag {
		"section" => {
			stack.push(BlockContainer::Section(Fb2Section {
				id: attr_by_local(e, b"id"),
				..Default::default()
			}));
		},
		"title" => {
			stack.push(BlockContainer::Title(Vec::new()));
		},
		"epigraph" => {
			stack.push(BlockContainer::Epigraph {
				id: attr_by_local(e, b"id"),
				blocks: Vec::new(),
				text_authors: Vec::new(),
			});
		},
		"cite" => {
			stack.push(BlockContainer::Cite {
				id: attr_by_local(e, b"id"),
				blocks: Vec::new(),
				text_authors: Vec::new(),
			});
		},
		"poem" => {
			stack.push(BlockContainer::Poem {
				id: attr_by_local(e, b"id"),
				title: Vec::new(),
				epigraphs: Vec::new(),
				stanzas: Vec::new(),
				text_authors: Vec::new(),
				date: None,
			});
		},
		"stanza" => {
			stack.push(BlockContainer::Stanza {
				title: Vec::new(),
				subtitle: None,
				lines: Vec::new(),
			});
		},
		"table" => {
			stack.push(BlockContainer::Table {
				id: attr_by_local(e, b"id"),
				rows: Vec::new(),
			});
		},
		"tr" => {
			stack.push(BlockContainer::TableRow(Vec::new()));
		},
		"p" | "subtitle" | "v" | "text-author" | "date" | "th" | "td" => {
			*active_leaf = Some(ActiveLeaf::new(tag, e));
		},
		"image" => {
			if let Some(target_id) = image_target_id(e) {
				let img = Fb2Block::Image {
					target_id,
					alt: attr_by_local(e, b"alt"),
					title: attr_by_local(e, b"title"),
				};
				push_block_to_parent(img, current_body, stack, true);
			}
		},
		"empty-line" => {
			push_block_to_parent(Fb2Block::EmptyLine, current_body, stack, false);
		},
		_ => {},
	}
}

fn handle_body_empty(
	tag: &str,
	e: &BytesStart<'_>,
	current_body: &mut Option<Fb2Body>,
	stack: &mut [BlockContainer],
	active_leaf: &mut Option<ActiveLeaf>,
) {
	if let Some(leaf) = active_leaf.as_mut() {
		if tag == "image" {
			if let Some(target_id) = image_target_id(e) {
				leaf.push_inline(Fb2Inline::Image {
					target_id,
					alt: attr_by_local(e, b"alt"),
					title: attr_by_local(e, b"title"),
				});
			}
		}
		return;
	}

	match tag {
		"empty-line" => {
			push_block_to_parent(Fb2Block::EmptyLine, current_body, stack, false);
		},
		"image" => {
			if let Some(target_id) = image_target_id(e) {
				let img = Fb2Block::Image {
					target_id,
					alt: attr_by_local(e, b"alt"),
					title: attr_by_local(e, b"title"),
				};
				push_block_to_parent(img, current_body, stack, true);
			}
		},
		"p" => {
			push_block_to_parent(
				Fb2Block::Paragraph {
					id: attr_by_local(e, b"id"),
					inlines: Vec::new(),
				},
				current_body,
				stack,
				false,
			);
		},
		_ => {},
	}
}

fn handle_body_end(
	tag: &str,
	current_body: &mut Option<Fb2Body>,
	stack: &mut Vec<BlockContainer>,
	active_leaf: &mut Option<ActiveLeaf>,
) {
	if let Some(mut leaf) = active_leaf.take() {
		if leaf.tag == tag {
			let leaf_id = leaf.id.clone();
			let is_header = leaf.is_header;
			let colspan = leaf.colspan.clone();
			let rowspan = leaf.rowspan.clone();
			let align = leaf.align.clone();
			let inlines = leaf.finish_all_inlines();

			match tag {
				"p" => {
					push_block_to_parent(
						Fb2Block::Paragraph {
							id: leaf_id,
							inlines,
						},
						current_body,
						stack,
						false,
					);
				},
				"subtitle" => {
					if let Some(BlockContainer::Stanza { subtitle, .. }) =
						stack.last_mut()
					{
						*subtitle = Some(inlines);
					} else {
						push_block_to_parent(
							Fb2Block::Subtitle {
								id: leaf_id,
								inlines,
							},
							current_body,
							stack,
							false,
						);
					}
				},
				"v" => {
					if let Some(BlockContainer::Stanza { lines, .. }) = stack.last_mut() {
						lines.push(inlines);
					} else {
						push_block_to_parent(
							Fb2Block::Paragraph {
								id: leaf_id,
								inlines,
							},
							current_body,
							stack,
							false,
						);
					}
				},
				"text-author" => match stack.last_mut() {
					Some(BlockContainer::Epigraph { text_authors, .. })
					| Some(BlockContainer::Cite { text_authors, .. })
					| Some(BlockContainer::Poem { text_authors, .. }) => {
						text_authors.push(inlines);
					},
					_ => {},
				},
				"date" => {
					if let Some(BlockContainer::Poem { date, .. }) = stack.last_mut() {
						let text = inlines_to_plain_text(&inlines);
						if !text.is_empty() {
							*date = Some(text);
						}
					}
				},
				"th" | "td" => {
					if let Some(BlockContainer::TableRow(cells)) = stack.last_mut() {
						cells.push(Fb2TableCell {
							is_header,
							colspan,
							rowspan,
							align,
							inlines,
						});
					}
				},
				_ => {},
			}
			return;
		} else {
			leaf.end_inline(tag);
			*active_leaf = Some(leaf);
			return;
		}
	}

	match tag {
		"title" => {
			if matches!(stack.last(), Some(BlockContainer::Title(_))) {
				if let Some(BlockContainer::Title(blocks)) = stack.pop() {
					match stack.last_mut() {
						Some(BlockContainer::Section(sec)) => {
							sec.title_text = title_blocks_to_text(&blocks);
							sec.title_blocks = blocks;
						},
						Some(BlockContainer::Poem { title, .. }) => *title = blocks,
						Some(BlockContainer::Stanza { title, .. }) => *title = blocks,
						None => {
							if let Some(body) = current_body.as_mut() {
								body.title_blocks = blocks;
							}
						},
						_ => {},
					}
				}
			}
		},
		"epigraph" => {
			if matches!(stack.last(), Some(BlockContainer::Epigraph { .. })) {
				if let Some(BlockContainer::Epigraph {
					id,
					blocks,
					text_authors,
				}) = stack.pop()
				{
					let epi = Fb2Block::Epigraph {
						id,
						blocks,
						text_authors,
					};
					match stack.last_mut() {
						Some(BlockContainer::Section(sec)) => sec.epigraphs.push(epi),
						Some(BlockContainer::Poem { epigraphs, .. }) => {
							epigraphs.push(epi)
						},
						None => {
							if let Some(body) = current_body.as_mut() {
								body.epigraphs.push(epi);
							}
						},
						_ => push_block_to_parent(epi, current_body, stack, false),
					}
				}
			}
		},
		"cite" => {
			if matches!(stack.last(), Some(BlockContainer::Cite { .. })) {
				if let Some(BlockContainer::Cite {
					id,
					blocks,
					text_authors,
				}) = stack.pop()
				{
					push_block_to_parent(
						Fb2Block::Cite {
							id,
							blocks,
							text_authors,
						},
						current_body,
						stack,
						false,
					);
				}
			}
		},
		"poem" => {
			if matches!(stack.last(), Some(BlockContainer::Poem { .. })) {
				if let Some(BlockContainer::Poem {
					id,
					title,
					epigraphs,
					stanzas,
					text_authors,
					date,
				}) = stack.pop()
				{
					push_block_to_parent(
						Fb2Block::Poem {
							id,
							title,
							epigraphs,
							stanzas,
							text_authors,
							date,
						},
						current_body,
						stack,
						false,
					);
				}
			}
		},
		"stanza" => {
			if matches!(stack.last(), Some(BlockContainer::Stanza { .. })) {
				if let Some(BlockContainer::Stanza {
					title,
					subtitle,
					lines,
				}) = stack.pop()
				{
					if let Some(BlockContainer::Poem { stanzas, .. }) = stack.last_mut() {
						stanzas.push(Fb2Stanza {
							title,
							subtitle,
							lines,
						});
					}
				}
			}
		},
		"tr" => {
			if matches!(stack.last(), Some(BlockContainer::TableRow(_))) {
				if let Some(BlockContainer::TableRow(cells)) = stack.pop() {
					if let Some(BlockContainer::Table { rows, .. }) = stack.last_mut() {
						rows.push(cells);
					}
				}
			}
		},
		"table" => {
			if matches!(stack.last(), Some(BlockContainer::Table { .. })) {
				if let Some(BlockContainer::Table { id, rows }) = stack.pop() {
					push_block_to_parent(
						Fb2Block::Table { id, rows },
						current_body,
						stack,
						false,
					);
				}
			}
		},
		"section" => {
			if matches!(stack.last(), Some(BlockContainer::Section(_))) {
				if let Some(BlockContainer::Section(section)) = stack.pop() {
					match stack.last_mut() {
						Some(BlockContainer::Section(parent)) => {
							parent.content.push(Fb2Node::Section(section));
						},
						None => {
							if let Some(body) = current_body.as_mut() {
								body.sections.push(section);
							}
						},
						_ => {},
					}
				}
			}
		},
		_ => {},
	}
}

fn push_block_to_parent(
	block: Fb2Block,
	current_body: &mut Option<Fb2Body>,
	stack: &mut [BlockContainer],
	is_cover_candidate: bool,
) {
	match stack.last_mut() {
		Some(BlockContainer::Title(blocks)) => blocks.push(block),
		Some(BlockContainer::Epigraph { blocks, .. }) => blocks.push(block),
		Some(BlockContainer::Cite { blocks, .. }) => blocks.push(block),
		Some(BlockContainer::Section(sec)) => {
			if is_cover_candidate && sec.cover_image.is_none() && sec.content.is_empty() {
				sec.cover_image = Some(block);
			} else {
				sec.content.push(Fb2Node::Block(block));
			}
		},
		None => {
			if let Some(body) = current_body.as_mut() {
				if is_cover_candidate
					&& body.cover_image.is_none()
					&& body.sections.is_empty()
					&& body.loose_blocks.is_empty()
				{
					body.cover_image = Some(block);
				} else {
					body.loose_blocks.push(block);
				}
			}
		},
		_ => {},
	}
}

fn image_target_id(e: &BytesStart<'_>) -> Option<String> {
	let href = attr_by_local(e, b"href")?;
	let trimmed = href.trim().trim_start_matches('#');
	(!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn attr_by_local(e: &BytesStart<'_>, target_local: &[u8]) -> Option<String> {
	for attr in e.attributes().flatten() {
		if local_name_bytes(attr.key.as_ref()) == target_local {
			if let Ok(val) = attr.unescape_value() {
				return Some(val.into_owned());
			}
			return Some(String::from_utf8_lossy(&attr.value).into_owned());
		}
	}
	None
}

fn local_name_bytes(raw: &[u8]) -> &[u8] {
	raw.rsplit(|b| *b == b':').next().unwrap_or(raw)
}

fn local_name_str(name: QName<'_>) -> String {
	String::from_utf8_lossy(local_name_bytes(name.as_ref())).to_ascii_lowercase()
}

fn apply_date_to_metadata(metadata: &mut Fb2Metadata, raw: &str) {
	if let Some((y, m, d)) = parse_pdf_date(raw.trim()) {
		metadata.year = Some(y);
		metadata.month = m;
		metadata.day = d;
	}
}

fn decode_fb2_binary(
	bin: ActiveBinary,
	seen_paths: &mut HashSet<String>,
) -> Option<Fb2Binary> {
	let id = bin.id.trim().to_string();
	if id.is_empty() {
		return None;
	}

	let compact: Vec<u8> = bin
		.base64_data
		.bytes()
		.filter(|b| !b.is_ascii_whitespace())
		.collect();
	if compact.is_empty() {
		return None;
	}

	let data = general_purpose::STANDARD
		.decode(&compact)
		.or_else(|_| general_purpose::STANDARD_NO_PAD.decode(&compact))
		.ok()?;
	if data.is_empty() {
		return None;
	}

	let normalized_declared = match bin.mime.trim().to_ascii_lowercase().as_str() {
		"image/jpg" => "image/jpeg".to_string(),
		other => other.to_string(),
	};
	let ext_hint = match normalized_declared.as_str() {
		"image/jpeg" => "jpg",
		"image/png" => "png",
		"image/webp" => "webp",
		"image/gif" => "gif",
		"image/avif" => "avif",
		"image/heif" => "heif",
		_ => Path::new(&id)
			.extension()
			.and_then(|e| e.to_str())
			.unwrap_or(""),
	};

	let content_type = ContentType::from_bytes_with_fallback(&data, ext_hint);
	if !content_type.is_image() {
		return None;
	}
	let mime = content_type.mime_type();
	let safe_path = unique_safe_image_path(&id, seen_paths);

	Some(Fb2Binary {
		id,
		safe_path,
		content_type,
		mime,
		data,
	})
}

fn unique_safe_image_path(id: &str, seen: &mut HashSet<String>) -> String {
	let mut base: String = id
		.chars()
		.map(|c| {
			if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
				c
			} else {
				'_'
			}
		})
		.collect();
	base = base.trim_matches('.').replace("..", "_");
	if base.is_empty() {
		base = "image".to_string();
	}

	let candidate = format!("images/{base}");
	if seen.insert(candidate.clone()) {
		return candidate;
	}

	let mut idx = 1usize;
	loop {
		let alt = format!("images/{idx}_{base}");
		if seen.insert(alt.clone()) {
			return alt;
		}
		idx += 1;
	}
}

pub(crate) fn inlines_to_plain_text(inlines: &[Fb2Inline]) -> String {
	let mut out = String::new();
	for item in inlines {
		match item {
			Fb2Inline::Text(t) => out.push_str(t),
			Fb2Inline::Emphasis(c)
			| Fb2Inline::Strong(c)
			| Fb2Inline::Strikethrough(c)
			| Fb2Inline::Sub(c)
			| Fb2Inline::Sup(c)
			| Fb2Inline::Code(c)
			| Fb2Inline::Link { children: c, .. } => {
				out.push_str(&inlines_to_plain_text(c));
			},
			Fb2Inline::Image { alt, .. } => {
				if let Some(a) = alt {
					out.push_str(a);
				}
			},
		}
	}
	out
}

pub(crate) fn title_blocks_to_text(blocks: &[Fb2Block]) -> Option<String> {
	let parts: Vec<String> = blocks
		.iter()
		.filter_map(|b| match b {
			Fb2Block::Paragraph { inlines, .. } | Fb2Block::Subtitle { inlines, .. } => {
				let s = normalize_inline_space(&inlines_to_plain_text(inlines));
				(!s.is_empty()).then_some(s)
			},
			_ => None,
		})
		.collect();

	(!parts.is_empty()).then(|| parts.join(" — "))
}

fn normalize_inline_space(input: &str) -> String {
	let mut out = String::with_capacity(input.len());
	let mut last_space = true;
	for ch in input.chars() {
		if ch.is_whitespace() {
			if !last_space {
				out.push(' ');
				last_space = true;
			}
		} else {
			out.push(ch);
			last_space = false;
		}
	}
	out.trim().to_string()
}

fn resolve_xml_entity(name: &str) -> Option<String> {
	match name {
		"amp" => Some("&".to_string()),
		"lt" => Some("<".to_string()),
		"gt" => Some(">".to_string()),
		"quot" => Some("\"".to_string()),
		"apos" => Some("'".to_string()),
		"nbsp" => Some("\u{00A0}".to_string()),
		_ => {
			if let Some(num) = name.strip_prefix('#') {
				let code = if let Some(hex) = num.strip_prefix(['x', 'X']) {
					u32::from_str_radix(hex, 16).ok()?
				} else {
					num.parse().ok()?
				};
				return char::from_u32(code).map(|c| c.to_string());
			}
			let wrapped = format!("&{name};");
			unescape(&wrapped).ok().map(|c| c.into_owned())
		},
	}
}
