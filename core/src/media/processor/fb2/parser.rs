use std::{
	borrow::Cow,
	collections::HashSet,
	fs::File,
	io::{self, BufRead, BufReader, Cursor, Read, Seek},
	path::Path,
};

use base64::{
	Engine as _,
	engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};
use encoding_rs::{CoderResult, Decoder, Encoding, UTF_8, UTF_16BE, UTF_16LE};
use quick_xml::{
	Reader,
	events::{BytesStart, Event},
	name::QName,
};
use zip::{ZipArchive, read::ZipFile};

use crate::{
	fs_utils::{ContentType, PathUtils},
	media::processor::error::MediaProcessorError,
	metadata::{ProcessedMediaMetadata, utils::parse_pdf_date},
	utils::xml::{local_name_bytes, normalize_whitespace, resolve_xml_entity},
};

/// Maximum uncompressed FB2 XML payload we will stream/parse (64 MiB).
pub const MAX_FB2_BYTES: usize = 64 * 1024 * 1024;
const MAX_VALIDATION_PEEK_BYTES: usize = 64 * 1024;
const MAX_FB2_ZIP_ENTRIES: usize = 1024;
const MAX_FB2_ZIP_COMPRESSION_RATIO: u64 = 100;
const RATIO_CHECK_MIN_UNCOMPRESSED: u64 = 1024 * 1024;

const FB2_BASE64_ENGINE: GeneralPurpose = GeneralPurpose::new(
	&base64::alphabet::STANDARD,
	GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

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

impl From<&Fb2Metadata> for ProcessedMediaMetadata {
	fn from(meta: &Fb2Metadata) -> Self {
		Self {
			format: Some("FB2".to_string()),
			title: meta.title.clone(),
			series: meta.sequence_name.clone(),
			number: meta.sequence_number,
			summary: meta.annotation.clone(),
			genres: (!meta.genres.is_empty()).then(|| meta.genres.clone()),
			tags: (!meta.tags.is_empty()).then(|| meta.tags.clone()),
			language: meta.language.clone(),
			year: meta.year,
			month: meta.month,
			day: meta.day,
			identifier_isbn: meta.isbn.clone(),
			identifier_uuid: meta.document_id.clone(),
			writers: (!meta.authors.is_empty()).then(|| meta.authors.clone()),
			publisher: meta.publisher.clone(),
			..Default::default()
		}
	}
}

impl Fb2Metadata {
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
pub(crate) struct Fb2Binary {
	pub id: String,
	pub safe_path: String,
	pub content_type: ContentType,
	pub data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub(crate) enum Fb2Inline {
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
pub(crate) struct Fb2TableCell {
	pub is_header: bool,
	pub colspan: Option<String>,
	pub rowspan: Option<String>,
	pub align: Option<String>,
	pub inlines: Vec<Fb2Inline>,
}

#[derive(Debug, Clone)]
pub(crate) enum Fb2Block {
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
pub(crate) struct Fb2Stanza {
	pub title: Vec<Fb2Block>,
	pub subtitle: Option<Vec<Fb2Inline>>,
	pub lines: Vec<Vec<Fb2Inline>>,
}

#[derive(Debug, Clone)]
pub(crate) enum Fb2Node {
	Block(Fb2Block),
	Section(Fb2Section),
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Fb2Section {
	pub id: Option<String>,
	pub title_text: Option<String>,
	pub title_blocks: Vec<Fb2Block>,
	pub epigraphs: Vec<Fb2Block>,
	pub cover_image: Option<Fb2Block>,
	pub content: Vec<Fb2Node>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Fb2Body {
	pub name: Option<String>,
	pub title_blocks: Vec<Fb2Block>,
	pub epigraphs: Vec<Fb2Block>,
	pub cover_image: Option<Fb2Block>,
	pub sections: Vec<Fb2Section>,
	pub loose_blocks: Vec<Fb2Block>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ParsedFb2 {
	pub metadata: Fb2Metadata,
	pub bodies: Vec<Fb2Body>,
	pub binaries: Vec<Fb2Binary>,
	pub has_image_binary: bool,
}

struct LimitedReader<R> {
	inner: R,
	remaining: usize,
}

impl<R> LimitedReader<R> {
	fn new(inner: R, max_bytes: usize) -> Self {
		Self {
			inner,
			remaining: max_bytes,
		}
	}
}

impl<R: Read> Read for LimitedReader<R> {
	fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
		if buf.is_empty() {
			return Ok(0);
		}
		let limit = buf.len().min(self.remaining.saturating_add(1));
		let n = self.inner.read(&mut buf[..limit])?;
		if n > self.remaining {
			return Err(io::Error::new(
				io::ErrorKind::InvalidData,
				format!("FB2 content exceeds maximum size of {MAX_FB2_BYTES} bytes"),
			));
		}
		self.remaining -= n;
		Ok(n)
	}
}

struct TranscodingReader<R> {
	inner: R,
	decoder: Decoder,
	in_buf: Vec<u8>,
	in_pos: usize,
	in_end: usize,
	out_buf: Vec<u8>,
	out_pos: usize,
	out_end: usize,
	eof: bool,
	done: bool,
}

impl<R: Read> TranscodingReader<R> {
	fn new(inner: R, encoding: &'static Encoding) -> Self {
		Self {
			inner,
			decoder: encoding.new_decoder_without_bom_handling(),
			in_buf: vec![0u8; 8 * 1024],
			in_pos: 0,
			in_end: 0,
			out_buf: vec![0u8; 32 * 1024],
			out_pos: 0,
			out_end: 0,
			eof: false,
			done: false,
		}
	}
}

impl<R: Read> Read for TranscodingReader<R> {
	fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
		if dst.is_empty() {
			return Ok(0);
		}

		while self.out_pos == self.out_end {
			if self.done {
				return Ok(0);
			}
			self.out_pos = 0;
			self.out_end = 0;

			if !self.eof && self.in_pos == self.in_end {
				self.in_pos = 0;
				self.in_end = 0;
				let n = loop {
					match self.inner.read(&mut self.in_buf) {
						Ok(n) => break n,
						Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
						Err(e) => return Err(e),
					}
				};
				if n == 0 {
					self.eof = true;
				} else {
					self.in_end = n;
				}
			}

			let (result, read, written, _) = self.decoder.decode_to_utf8(
				&self.in_buf[self.in_pos..self.in_end],
				&mut self.out_buf,
				self.eof,
			);
			self.in_pos += read;
			self.out_end = written;

			if self.eof
				&& self.in_pos == self.in_end
				&& matches!(result, CoderResult::InputEmpty)
			{
				self.done = true;
			}
		}

		let available = self.out_end - self.out_pos;
		let to_copy = dst.len().min(available);
		dst[..to_copy]
			.copy_from_slice(&self.out_buf[self.out_pos..self.out_pos + to_copy]);
		self.out_pos += to_copy;
		Ok(to_copy)
	}
}

fn detect_encoding_from_head(head: &[u8]) -> (&'static Encoding, usize) {
	if let Some((encoding, bom_len)) = Encoding::for_bom(head) {
		return (encoding, bom_len);
	}

	if head.len() >= 4 {
		if head[0] == 0x00
			&& head[1] == b'<'
			&& head[2] == 0x00
			&& matches!(head[3], b'?' | b'F' | b'f')
		{
			return (UTF_16BE, 0);
		}
		if head[0] == b'<'
			&& head[1] == 0x00
			&& matches!(head[2], b'?' | b'F' | b'f')
			&& head[3] == 0x00
		{
			return (UTF_16LE, 0);
		}
	}

	if let Some(enc) = detect_xml_prolog_encoding(head) {
		return (enc, 0);
	}

	(UTF_8, 0)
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

fn map_io_error(err: io::Error) -> MediaProcessorError {
	match err.kind() {
		io::ErrorKind::NotFound => MediaProcessorError::FileNotFound,
		io::ErrorKind::InvalidData => MediaProcessorError::Fb2Read(err.to_string()),
		_ => MediaProcessorError::Io(err),
	}
}

fn read_head<R: Read>(
	reader: &mut R,
	max_bytes: usize,
) -> Result<Vec<u8>, MediaProcessorError> {
	let mut head = Vec::with_capacity(max_bytes);
	let mut chunk = [0u8; 512];
	while head.len() < max_bytes {
		let want = (max_bytes - head.len()).min(chunk.len());
		match reader.read(&mut chunk[..want]) {
			Ok(0) => break,
			Ok(n) => head.extend_from_slice(&chunk[..n]),
			Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
			Err(e) => return Err(map_io_error(e)),
		}
	}
	Ok(head)
}

fn open_utf8_stream<'a, R: Read + 'a>(
	reader: R,
	max_bytes: usize,
) -> Result<Box<dyn Read + 'a>, MediaProcessorError> {
	let mut limited = LimitedReader::new(reader, max_bytes);
	let head = read_head(&mut limited, 512)?;
	let (encoding, bom_len) = detect_encoding_from_head(&head);

	let mut cursor = Cursor::new(head);
	cursor.set_position(bom_len as u64);
	let chained = cursor.chain(limited);

	if encoding == UTF_8 {
		Ok(Box::new(chained))
	} else {
		Ok(Box::new(TranscodingReader::new(chained, encoding)))
	}
}

fn check_zip_entry_bounds(entry: &ZipFile<'_>) -> Result<(), MediaProcessorError> {
	let size = entry.size();
	if size > MAX_FB2_BYTES as u64 {
		return Err(MediaProcessorError::Fb2Read(format!(
			"FB2 entry exceeds maximum size of {MAX_FB2_BYTES} bytes"
		)));
	}

	let compressed = entry.compressed_size();
	if size > RATIO_CHECK_MIN_UNCOMPRESSED
		&& (compressed == 0 || size / compressed > MAX_FB2_ZIP_COMPRESSION_RATIO)
	{
		return Err(MediaProcessorError::Fb2Read(
			"FB2 zip entry exceeds maximum allowed compression ratio".to_string(),
		));
	}

	Ok(())
}

fn find_fb2_entry_index<R: Read + Seek>(
	archive: &mut ZipArchive<R>,
) -> Result<usize, MediaProcessorError> {
	if archive.len() > MAX_FB2_ZIP_ENTRIES {
		return Err(MediaProcessorError::Fb2Read(format!(
			"FB2 zip archive exceeds maximum entry count of {MAX_FB2_ZIP_ENTRIES}"
		)));
	}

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

fn configure_fb2_reader<R: BufRead>(mut reader: Reader<R>) -> Reader<R> {
	let cfg = reader.config_mut();
	cfg.trim_text(false);
	cfg.check_end_names = false;
	reader
}

fn with_fb2_xml_reader<T>(
	path: &Path,
	f: impl FnOnce(
		&mut Reader<BufReader<Box<dyn Read + '_>>>,
	) -> Result<T, MediaProcessorError>,
) -> Result<T, MediaProcessorError> {
	let file = File::open(path).map_err(map_io_error)?;

	if path.is_fb2_zip_path() {
		let mut archive = ZipArchive::new(BufReader::new(file))?;
		let idx = find_fb2_entry_index(&mut archive)?;
		let entry = archive.by_index(idx)?;
		check_zip_entry_bounds(&entry)?;
		let stream = open_utf8_stream(entry, MAX_FB2_BYTES)?;
		let mut reader =
			configure_fb2_reader(Reader::from_reader(BufReader::new(stream)));
		f(&mut reader)
	} else {
		let len = file.metadata().map(|m| m.len()).unwrap_or(0);
		if len > MAX_FB2_BYTES as u64 {
			return Err(MediaProcessorError::Fb2Read(format!(
				"FB2 file exceeds maximum size of {MAX_FB2_BYTES} bytes"
			)));
		}
		let stream = open_utf8_stream(file, MAX_FB2_BYTES)?;
		let mut reader =
			configure_fb2_reader(Reader::from_reader(BufReader::new(stream)));
		f(&mut reader)
	}
}

/// Validate that raw bytes appear to be a genuine FictionBook XML file.
pub fn validate_fb2_bytes(bytes: &[u8]) -> Result<(), MediaProcessorError> {
	if bytes.is_empty() {
		return Err(MediaProcessorError::Fb2Read(
			"FB2 file is empty".to_string(),
		));
	}

	if let Some(kind) = infer::get(bytes) {
		if !matches!(kind.mime_type(), "text/xml" | "application/xml") {
			return Err(MediaProcessorError::Fb2Read(format!(
				"Invalid FB2 content: inferred disallowed type {}",
				kind.mime_type()
			)));
		}
	}

	let peek = &bytes[..bytes.len().min(MAX_VALIDATION_PEEK_BYTES)];
	let stream = open_utf8_stream(Cursor::new(peek), MAX_VALIDATION_PEEK_BYTES)?;
	let mut reader = configure_fb2_reader(Reader::from_reader(BufReader::new(stream)));
	let mut buf = Vec::new();

	loop {
		match reader.read_event_into(&mut buf) {
			Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
				if local_name_bytes(e.name().as_ref())
					.eq_ignore_ascii_case(b"fictionbook")
				{
					return Ok(());
				}
				return Err(MediaProcessorError::Fb2Read(
					"File root element is not <FictionBook>".to_string(),
				));
			},
			Ok(Event::Decl(_))
			| Ok(Event::Comment(_))
			| Ok(Event::PI(_))
			| Ok(Event::DocType(_)) => {},
			Ok(Event::Text(ref e)) => {
				let is_ws = std::str::from_utf8(e.as_ref())
					.map(|s| s.trim_start_matches('\u{feff}').trim().is_empty())
					.unwrap_or(false);
				if !is_ws {
					return Err(MediaProcessorError::Fb2Read(
						"File contains non-whitespace content before <FictionBook> root element"
							.to_string(),
					));
				}
			},
			Ok(Event::Eof) => {
				return Err(MediaProcessorError::Fb2Read(
					"File does not contain a <FictionBook> root element".to_string(),
				));
			},
			Err(err) => {
				return Err(MediaProcessorError::Fb2Read(format!(
					"Invalid XML in FB2 file: {err}"
				)));
			},
			_ => {},
		}
		buf.clear();
	}
}

/// Validate that a `.fb2.zip` archive contains a valid `.fb2` file.
pub fn validate_fb2_zip_reader<R: Read + Seek>(
	reader: R,
) -> Result<(), MediaProcessorError> {
	let mut archive = ZipArchive::new(reader)?;
	let fb2_idx = find_fb2_entry_index(&mut archive)?;
	let mut entry = archive.by_index(fb2_idx)?;
	check_zip_entry_bounds(&entry)?;

	let cap = MAX_VALIDATION_PEEK_BYTES.min(entry.size() as usize);
	let mut buf = Vec::with_capacity(cap);
	(&mut entry)
		.take(MAX_VALIDATION_PEEK_BYTES as u64)
		.read_to_end(&mut buf)?;

	validate_fb2_bytes(&buf)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum DescSection {
	#[default]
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum LeafKind {
	P,
	Subtitle,
	V,
	TextAuthor,
	Date,
	Th,
	Td,
}

impl LeafKind {
	fn from_tag(tag: &[u8]) -> Option<Self> {
		match tag {
			b"p" => Some(Self::P),
			b"subtitle" => Some(Self::Subtitle),
			b"v" => Some(Self::V),
			b"text-author" => Some(Self::TextAuthor),
			b"date" => Some(Self::Date),
			b"th" => Some(Self::Th),
			b"td" => Some(Self::Td),
			_ => None,
		}
	}
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InlineKind {
	Emphasis,
	Strong,
	Strikethrough,
	Sub,
	Sup,
	Code,
	Link,
}

impl InlineKind {
	fn from_tag(tag: &[u8]) -> Option<Self> {
		match tag {
			b"emphasis" | b"i" | b"em" => Some(Self::Emphasis),
			b"strong" | b"b" => Some(Self::Strong),
			b"strikethrough" | b"s" | b"del" => Some(Self::Strikethrough),
			b"sub" => Some(Self::Sub),
			b"sup" => Some(Self::Sup),
			b"code" => Some(Self::Code),
			b"a" => Some(Self::Link),
			_ => None,
		}
	}
}

struct InlineFrame {
	kind: InlineKind,
	href: Option<String>,
	link_type: Option<String>,
	children: Vec<Fb2Inline>,
}

struct FinishedLeaf {
	kind: LeafKind,
	id: Option<String>,
	colspan: Option<String>,
	rowspan: Option<String>,
	align: Option<String>,
	inlines: Vec<Fb2Inline>,
}

struct ActiveLeaf {
	kind: LeafKind,
	id: Option<String>,
	colspan: Option<String>,
	rowspan: Option<String>,
	align: Option<String>,
	inlines: Vec<Fb2Inline>,
	inline_stack: Vec<InlineFrame>,
}

impl ActiveLeaf {
	fn new(kind: LeafKind, e: &BytesStart<'_>) -> Self {
		Self {
			kind,
			id: attr_by_local(e, b"id"),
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

	fn start_inline(&mut self, tag: &[u8], e: &BytesStart<'_>) -> bool {
		let Some(kind) = InlineKind::from_tag(tag) else {
			return false;
		};

		self.inline_stack.push(InlineFrame {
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

	fn end_inline(&mut self, closing_kind: InlineKind) {
		if let Some(idx) = self
			.inline_stack
			.iter()
			.rposition(|frame| frame.kind == closing_kind)
		{
			while self.inline_stack.len() > idx {
				if let Some(frame) = self.inline_stack.pop() {
					self.pop_frame(frame);
				}
			}
		}
	}

	fn finish(mut self) -> FinishedLeaf {
		while let Some(frame) = self.inline_stack.pop() {
			self.pop_frame(frame);
		}
		FinishedLeaf {
			kind: self.kind,
			id: self.id,
			colspan: self.colspan,
			rowspan: self.rowspan,
			align: self.align,
			inlines: self.inlines,
		}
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

fn local_tag_lower<'a>(name: QName<'_>, buf: &'a mut [u8; 32]) -> &'a [u8] {
	let raw = local_name_bytes(name.as_ref());
	let len = raw.len().min(buf.len());
	for (dst, src) in buf[..len].iter_mut().zip(raw[..len].iter()) {
		*dst = src.to_ascii_lowercase();
	}
	&buf[..len]
}

fn is_container_end_tag(tag: &[u8]) -> bool {
	matches!(
		tag,
		b"section"
			| b"title"
			| b"epigraph"
			| b"cite" | b"poem"
			| b"stanza"
			| b"table"
			| b"tr" | b"body"
	)
}

fn is_body_block_start_tag(tag: &[u8]) -> bool {
	matches!(
		tag,
		b"section"
			| b"title"
			| b"epigraph"
			| b"cite" | b"poem"
			| b"stanza"
			| b"table"
			| b"tr" | b"p"
			| b"subtitle"
			| b"v" | b"text-author"
			| b"date" | b"th"
			| b"td" | b"empty-line"
	)
}

#[derive(Default)]
struct DescParserState {
	desc_section: DescSection,
	text_buf: String,
	current_author: Option<AuthorBuilder>,
	annotation_paras: Vec<String>,
	annotation_para_buf: String,
	in_annotation: bool,
	in_coverpage: bool,
}

impl DescParserState {
	fn handle_start(&mut self, tag: &[u8], e: &BytesStart<'_>, meta: &mut Fb2Metadata) {
		match tag {
			b"title-info" => self.desc_section = DescSection::TitleInfo,
			b"publish-info" => self.desc_section = DescSection::PublishInfo,
			b"document-info" => self.desc_section = DescSection::DocumentInfo,
			b"author" if self.desc_section == DescSection::TitleInfo => {
				self.current_author = Some(AuthorBuilder::default());
			},
			b"annotation" if self.desc_section == DescSection::TitleInfo => {
				self.in_annotation = true;
			},
			b"p" | b"v" | b"subtitle" if self.in_annotation => {
				self.annotation_para_buf.clear();
			},
			b"coverpage" if self.desc_section == DescSection::TitleInfo => {
				self.in_coverpage = true;
			},
			b"image" if self.in_coverpage && meta.cover_id.is_none() => {
				if let Some(href) = attr_by_local(e, b"href") {
					let id = href.trim_start_matches('#').to_string();
					if !id.is_empty() {
						meta.cover_id = Some(id);
					}
				}
			},
			b"date" if self.desc_section == DescSection::TitleInfo => {
				if let Some(val) = attr_by_local(e, b"value") {
					apply_date_to_metadata(meta, &val);
				}
				self.text_buf.clear();
			},
			b"sequence" if self.desc_section == DescSection::TitleInfo => {
				if meta.sequence_name.is_none() {
					if let Some(name) = attr_by_local(e, b"name") {
						let trimmed = name.trim();
						if !trimmed.is_empty() {
							meta.sequence_name = Some(trimmed.to_string());
						}
					}
					if let Some(num) = attr_by_local(e, b"number") {
						meta.sequence_number = num.trim().parse::<f64>().ok();
					}
				}
			},
			_ => self.text_buf.clear(),
		}
	}

	fn handle_empty(&mut self, tag: &[u8], e: &BytesStart<'_>, meta: &mut Fb2Metadata) {
		match tag {
			b"image" if self.in_coverpage && meta.cover_id.is_none() => {
				if let Some(href) = attr_by_local(e, b"href") {
					let id = href.trim_start_matches('#').to_string();
					if !id.is_empty() {
						meta.cover_id = Some(id);
					}
				}
			},
			b"sequence" if self.desc_section == DescSection::TitleInfo => {
				if meta.sequence_name.is_none() {
					if let Some(name) = attr_by_local(e, b"name") {
						let trimmed = name.trim();
						if !trimmed.is_empty() {
							meta.sequence_name = Some(trimmed.to_string());
						}
					}
					if let Some(num) = attr_by_local(e, b"number") {
						meta.sequence_number = num.trim().parse::<f64>().ok();
					}
				}
			},
			b"date" if self.desc_section == DescSection::TitleInfo => {
				if let Some(val) = attr_by_local(e, b"value") {
					apply_date_to_metadata(meta, &val);
				}
			},
			_ => {},
		}
	}

	fn handle_end(&mut self, tag: &[u8], meta: &mut Fb2Metadata) -> bool {
		let mut finished_description = false;
		match tag {
			b"description" => {
				if !self.annotation_paras.is_empty() {
					meta.annotation = Some(self.annotation_paras.join("\n\n"));
				}
				self.desc_section = DescSection::None;
				self.in_annotation = false;
				self.in_coverpage = false;
				finished_description = true;
			},
			b"title-info" | b"publish-info" | b"document-info" => {
				self.desc_section = DescSection::None;
			},
			b"author" if self.desc_section == DescSection::TitleInfo => {
				if let Some(author) = self.current_author.take() {
					if let Some(full) = author.build() {
						meta.authors.push(full);
					}
				}
			},
			b"first-name" | b"middle-name" | b"last-name" | b"nickname" => {
				if let Some(author) = self.current_author.as_mut() {
					let val = self.text_buf.trim().to_string();
					match tag {
						b"first-name" => author.first = val,
						b"middle-name" => author.middle = val,
						b"last-name" => author.last = val,
						b"nickname" => author.nickname = val,
						_ => {},
					}
				}
			},
			b"annotation" if self.in_annotation => self.in_annotation = false,
			b"p" | b"v" | b"subtitle" if self.in_annotation => {
				let cleaned = normalize_whitespace(&self.annotation_para_buf, false);
				if !cleaned.is_empty() {
					self.annotation_paras.push(cleaned);
				}
				self.annotation_para_buf.clear();
			},
			b"coverpage" => self.in_coverpage = false,
			b"book-title" if self.desc_section == DescSection::TitleInfo => {
				let val = self.text_buf.trim().to_string();
				if !val.is_empty() && meta.title.is_none() {
					meta.title = Some(val);
				}
			},
			b"genre" if self.desc_section == DescSection::TitleInfo => {
				let val = self.text_buf.trim().to_string();
				if !val.is_empty() {
					meta.genres.push(val);
				}
			},
			b"keywords" if self.desc_section == DescSection::TitleInfo => {
				for kw in self.text_buf.split([',', ';']) {
					let trimmed = kw.trim();
					if !trimmed.is_empty() {
						meta.tags.push(trimmed.to_string());
					}
				}
			},
			b"lang" if self.desc_section == DescSection::TitleInfo => {
				let val = self.text_buf.trim().to_string();
				if !val.is_empty() && meta.language.is_none() {
					meta.language = Some(val);
				}
			},
			b"date" if self.desc_section == DescSection::TitleInfo => {
				if meta.year.is_none() {
					let val = self.text_buf.trim();
					if !val.is_empty() {
						apply_date_to_metadata(meta, val);
					}
				}
			},
			b"publisher" if self.desc_section == DescSection::PublishInfo => {
				let val = self.text_buf.trim().to_string();
				if !val.is_empty() && meta.publisher.is_none() {
					meta.publisher = Some(val);
				}
			},
			b"year" if self.desc_section == DescSection::PublishInfo => {
				if meta.year.is_none() {
					if let Ok(y) = self.text_buf.trim().parse::<i32>() {
						meta.year = Some(y);
					}
				}
			},
			b"isbn" if self.desc_section == DescSection::PublishInfo => {
				let val = self.text_buf.trim().to_string();
				if !val.is_empty() && meta.isbn.is_none() {
					meta.isbn = Some(val);
				}
			},
			b"id" if self.desc_section == DescSection::DocumentInfo => {
				let val = self.text_buf.trim().to_string();
				if !val.is_empty() && meta.document_id.is_none() {
					meta.document_id = Some(val);
				}
			},
			_ => {},
		}
		self.text_buf.clear();
		finished_description
	}

	fn push_text(&mut self, text: &str) {
		if self.in_annotation {
			self.annotation_para_buf.push_str(text);
		} else {
			self.text_buf.push_str(text);
		}
	}
}

/// Stream and parse an `.fb2` or `.fb2.zip` file from disk.
pub(crate) fn parse_fb2_file(
	path: &Path,
	parse_binaries: bool,
) -> Result<ParsedFb2, MediaProcessorError> {
	with_fb2_xml_reader(path, |reader| parse_fb2_xml_reader(reader, parse_binaries))
}

/// Stream only `<description>` metadata from an `.fb2` or `.fb2.zip` file, stopping at `</description>`.
pub(crate) fn parse_fb2_metadata(
	path: &Path,
) -> Result<Fb2Metadata, MediaProcessorError> {
	with_fb2_xml_reader(path, |reader| {
		let mut meta = Fb2Metadata::default();
		let mut desc = DescParserState::default();
		let mut mode = TopMode::Root;
		let mut saw_fictionbook = false;
		let mut buf = Vec::new();
		let mut tag_buf = [0u8; 32];

		loop {
			match reader.read_event_into(&mut buf) {
				Ok(Event::Start(ref e)) => {
					let tag = local_tag_lower(e.name(), &mut tag_buf);
					match mode {
						TopMode::Root => {
							if tag == b"fictionbook" {
								saw_fictionbook = true;
							} else if tag == b"description" {
								mode = TopMode::Description;
							} else if tag == b"body" || tag == b"binary" {
								break;
							}
						},
						TopMode::Description => desc.handle_start(tag, e, &mut meta),
						TopMode::Body | TopMode::Binary => break,
					}
				},
				Ok(Event::Empty(ref e)) => {
					let tag = local_tag_lower(e.name(), &mut tag_buf);
					if mode == TopMode::Root && tag == b"fictionbook" {
						saw_fictionbook = true;
					} else if mode == TopMode::Description {
						desc.handle_empty(tag, e, &mut meta);
					}
				},
				Ok(Event::End(ref e)) => {
					let tag = local_tag_lower(e.name(), &mut tag_buf);
					if mode == TopMode::Description && desc.handle_end(tag, &mut meta) {
						break;
					}
				},
				Ok(Event::Text(ref e)) if mode == TopMode::Description => {
					let text = decode_text_cow(e.as_ref());
					desc.push_text(&text);
				},
				Ok(Event::GeneralRef(ref e)) if mode == TopMode::Description => {
					if let Ok(name) = std::str::from_utf8(e.as_ref()) {
						if let Some(resolved) = resolve_xml_entity(name) {
							desc.push_text(&resolved);
						}
					}
				},
				Ok(Event::CData(ref e)) if mode == TopMode::Description => {
					let text = decode_text_cow(e.as_ref());
					desc.push_text(&text);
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

		Ok(meta)
	})
}

/// Stream an `.fb2` or `.fb2.zip` file and decode only the cover `<binary>` image.
pub(crate) fn parse_fb2_cover(
	path: &Path,
) -> Result<(ContentType, Vec<u8>), MediaProcessorError> {
	with_fb2_xml_reader(path, |reader| {
		let mut meta = Fb2Metadata::default();
		let mut desc = DescParserState::default();
		let mut mode = TopMode::Root;
		let mut saw_fictionbook = false;
		let mut body_depth = 0usize;
		let mut active_binary: Option<ActiveBinary> = None;
		let mut first_fallback: Option<(ContentType, Vec<u8>)> = None;
		let mut seen_paths = HashSet::new();
		let mut buf = Vec::new();
		let mut tag_buf = [0u8; 32];

		loop {
			match reader.read_event_into(&mut buf) {
				Ok(Event::Start(ref e)) => {
					let tag = local_tag_lower(e.name(), &mut tag_buf);
					match mode {
						TopMode::Root => {
							if tag == b"fictionbook" {
								saw_fictionbook = true;
							} else if tag == b"description" {
								mode = TopMode::Description;
							} else if tag == b"body" {
								mode = TopMode::Body;
								body_depth = 1;
							} else if tag == b"binary" {
								mode = TopMode::Binary;
								let bin_id = attr_by_local(e, b"id").unwrap_or_default();
								let matches_target =
									meta.cover_id.as_deref().is_some_and(|t| {
										t.eq_ignore_ascii_case(bin_id.trim())
									});
								if matches_target || first_fallback.is_none() {
									active_binary = Some(ActiveBinary {
										id: bin_id,
										mime: attr_by_local(e, b"content-type")
											.unwrap_or_default(),
										base64_data: String::new(),
									});
								}
							}
						},
						TopMode::Description => desc.handle_start(tag, e, &mut meta),
						TopMode::Body => {
							if tag == b"body" {
								body_depth += 1;
							}
						},
						TopMode::Binary => {},
					}
				},
				Ok(Event::Empty(ref e)) => {
					let tag = local_tag_lower(e.name(), &mut tag_buf);
					match mode {
						TopMode::Root => {
							if tag == b"fictionbook" {
								saw_fictionbook = true;
							}
						},
						TopMode::Description => desc.handle_empty(tag, e, &mut meta),
						TopMode::Body | TopMode::Binary => {},
					}
				},
				Ok(Event::End(ref e)) => {
					let tag = local_tag_lower(e.name(), &mut tag_buf);
					match mode {
						TopMode::Root => {},
						TopMode::Description => {
							if desc.handle_end(tag, &mut meta) {
								mode = TopMode::Root;
							}
						},
						TopMode::Body => {
							if tag == b"body" {
								body_depth = body_depth.saturating_sub(1);
								if body_depth == 0 {
									mode = TopMode::Root;
								}
							}
						},
						TopMode::Binary => {
							if tag == b"binary" {
								if let Some(bin) = active_binary.take() {
									let is_explicit =
										meta.cover_id.as_deref().is_some_and(|t| {
											t.eq_ignore_ascii_case(bin.id.trim())
										});
									if let Some(decoded) =
										decode_fb2_binary(bin, &mut seen_paths)
									{
										if is_explicit || meta.cover_id.is_none() {
											return Ok((
												decoded.content_type,
												decoded.data,
											));
										}
										if first_fallback.is_none() {
											first_fallback = Some((
												decoded.content_type,
												decoded.data,
											));
										}
									}
								}
								mode = TopMode::Root;
							}
						},
					}
				},
				Ok(Event::Text(ref e)) => match mode {
					TopMode::Description => {
						let text = decode_text_cow(e.as_ref());
						desc.push_text(&text);
					},
					TopMode::Binary => {
						if let Some(bin) = active_binary.as_mut() {
							if let Ok(s) = std::str::from_utf8(e.as_ref()) {
								bin.base64_data.push_str(s);
							}
						}
					},
					TopMode::Root | TopMode::Body => {},
				},
				Ok(Event::GeneralRef(ref e)) if mode == TopMode::Description => {
					if let Ok(name) = std::str::from_utf8(e.as_ref()) {
						if let Some(resolved) = resolve_xml_entity(name) {
							desc.push_text(&resolved);
						}
					}
				},
				Ok(Event::CData(ref e)) if mode == TopMode::Description => {
					let text = decode_text_cow(e.as_ref());
					desc.push_text(&text);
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

		first_fallback.ok_or(MediaProcessorError::CoverNotFound)
	})
}

/// Parse an FB2 XML string into structured metadata, bodies, and binaries.
#[cfg(test)]
pub(crate) fn parse_fb2_xml(xml: &str) -> Result<ParsedFb2, MediaProcessorError> {
	let mut reader = configure_fb2_reader(Reader::from_str(xml));
	parse_fb2_xml_reader(&mut reader, true)
}

pub(crate) fn parse_fb2_xml_reader<R: BufRead>(
	reader: &mut Reader<R>,
	parse_binaries: bool,
) -> Result<ParsedFb2, MediaProcessorError> {
	let mut parsed = ParsedFb2::default();
	let mut seen_binary_paths = HashSet::new();

	let mut mode = TopMode::Root;
	let mut saw_fictionbook = false;

	let mut desc = DescParserState::default();

	let mut current_body: Option<Fb2Body> = None;
	let mut container_stack: Vec<BlockContainer> = Vec::new();
	let mut active_leaf: Option<ActiveLeaf> = None;

	let mut active_binary: Option<ActiveBinary> = None;

	let mut buf = Vec::new();
	let mut tag_buf = [0u8; 32];

	loop {
		match reader.read_event_into(&mut buf) {
			Ok(Event::Start(ref e)) => {
				let tag = local_tag_lower(e.name(), &mut tag_buf);
				match mode {
					TopMode::Root => {
						if tag == b"fictionbook" {
							saw_fictionbook = true;
						} else if tag == b"description" {
							mode = TopMode::Description;
						} else if tag == b"body" {
							mode = TopMode::Body;
							current_body = Some(Fb2Body {
								name: attr_by_local(e, b"name"),
								..Default::default()
							});
						} else if tag == b"binary" {
							mode = TopMode::Binary;
							if parse_binaries {
								active_binary = Some(ActiveBinary {
									id: attr_by_local(e, b"id").unwrap_or_default(),
									mime: attr_by_local(e, b"content-type")
										.unwrap_or_default(),
									base64_data: String::new(),
								});
							} else if !parsed.has_image_binary {
								let is_img = attr_by_local(e, b"content-type")
									.is_some_and(|m| {
										m.trim()
											.to_ascii_lowercase()
											.starts_with("image/")
									}) || attr_by_local(e, b"id")
									.is_some_and(|id| !id.trim().is_empty());
								if is_img {
									parsed.has_image_binary = true;
								}
							}
						}
					},
					TopMode::Description => {
						desc.handle_start(tag, e, &mut parsed.metadata);
					},
					TopMode::Body => {
						handle_body_start(
							tag,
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
				let tag = local_tag_lower(e.name(), &mut tag_buf);
				match mode {
					TopMode::Root => {
						if tag == b"fictionbook" {
							saw_fictionbook = true;
						}
					},
					TopMode::Description => {
						desc.handle_empty(tag, e, &mut parsed.metadata);
					},
					TopMode::Body => {
						handle_body_empty(
							tag,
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
				let tag = local_tag_lower(e.name(), &mut tag_buf);
				match mode {
					TopMode::Root => {},
					TopMode::Description => {
						if desc.handle_end(tag, &mut parsed.metadata) {
							mode = TopMode::Root;
						}
					},
					TopMode::Body => {
						if tag == b"body" {
							flush_active_leaf(
								&mut active_leaf,
								&mut current_body,
								&mut container_stack,
							);
							if container_stack.is_empty() {
								if let Some(body) = current_body.take() {
									parsed.bodies.push(body);
								}
								mode = TopMode::Root;
							} else {
								flush_remaining_body(
									&mut active_leaf,
									&mut current_body,
									&mut container_stack,
									&mut parsed.bodies,
								);
								mode = TopMode::Root;
							}
						} else {
							handle_body_end(
								tag,
								&mut current_body,
								&mut container_stack,
								&mut active_leaf,
							);
						}
					},
					TopMode::Binary => {
						if tag == b"binary" {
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
				let text = decode_text_cow(e.as_ref());
				dispatch_text(
					mode,
					&text,
					&mut desc,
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
							&mut desc,
							&mut active_leaf,
							&mut active_binary,
						);
					}
				}
			},
			Ok(Event::CData(ref e)) => {
				let text = decode_text_cow(e.as_ref());
				dispatch_text(
					mode,
					&text,
					&mut desc,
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

	if mode == TopMode::Description && !desc.annotation_paras.is_empty() {
		parsed.metadata.annotation = Some(desc.annotation_paras.join("\n\n"));
	}
	flush_remaining_body(
		&mut active_leaf,
		&mut current_body,
		&mut container_stack,
		&mut parsed.bodies,
	);

	if !saw_fictionbook {
		return Err(MediaProcessorError::Fb2Read(
			"Document is missing <FictionBook> root element".to_string(),
		));
	}

	Ok(parsed)
}

fn decode_text_cow(bytes: &[u8]) -> Cow<'_, str> {
	match std::str::from_utf8(bytes) {
		Ok(s) => Cow::Borrowed(s),
		Err(_) => String::from_utf8_lossy(bytes),
	}
}

fn dispatch_text(
	mode: TopMode,
	text: &str,
	desc: &mut DescParserState,
	active_leaf: &mut Option<ActiveLeaf>,
	active_binary: &mut Option<ActiveBinary>,
) {
	match mode {
		TopMode::Description => desc.push_text(text),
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

fn flush_active_leaf(
	active_leaf: &mut Option<ActiveLeaf>,
	current_body: &mut Option<Fb2Body>,
	stack: &mut [BlockContainer],
) {
	let Some(leaf) = active_leaf.take() else {
		return;
	};
	let FinishedLeaf {
		kind,
		id: leaf_id,
		colspan,
		rowspan,
		align,
		inlines,
	} = leaf.finish();

	match kind {
		LeafKind::P => {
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
		LeafKind::Subtitle => {
			if let Some(BlockContainer::Stanza { subtitle, .. }) = stack.last_mut() {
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
		LeafKind::V => {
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
		LeafKind::TextAuthor => match stack.last_mut() {
			Some(BlockContainer::Epigraph { text_authors, .. })
			| Some(BlockContainer::Cite { text_authors, .. })
			| Some(BlockContainer::Poem { text_authors, .. }) => {
				text_authors.push(inlines);
			},
			_ => {},
		},
		LeafKind::Date => {
			if let Some(BlockContainer::Poem { date, .. }) = stack.last_mut() {
				let text = inlines_to_plain_text(&inlines);
				if !text.is_empty() {
					*date = Some(text);
				}
			}
		},
		LeafKind::Th | LeafKind::Td => {
			if let Some(BlockContainer::TableRow(cells)) = stack.last_mut() {
				cells.push(Fb2TableCell {
					is_header: kind == LeafKind::Th,
					colspan,
					rowspan,
					align,
					inlines,
				});
			}
		},
	}
}

fn pop_block_container(
	container: BlockContainer,
	current_body: &mut Option<Fb2Body>,
	stack: &mut [BlockContainer],
) {
	match container {
		BlockContainer::Title(blocks) => match stack.last_mut() {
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
		},
		BlockContainer::Epigraph {
			id,
			blocks,
			text_authors,
		} => {
			let epi = Fb2Block::Epigraph {
				id,
				blocks,
				text_authors,
			};
			match stack.last_mut() {
				Some(BlockContainer::Section(sec)) => sec.epigraphs.push(epi),
				Some(BlockContainer::Poem { epigraphs, .. }) => epigraphs.push(epi),
				None => {
					if let Some(body) = current_body.as_mut() {
						body.epigraphs.push(epi);
					}
				},
				_ => push_block_to_parent(epi, current_body, stack, false),
			}
		},
		BlockContainer::Cite {
			id,
			blocks,
			text_authors,
		} => {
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
		},
		BlockContainer::Poem {
			id,
			title,
			epigraphs,
			stanzas,
			text_authors,
			date,
		} => {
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
		},
		BlockContainer::Stanza {
			title,
			subtitle,
			lines,
		} => {
			if let Some(BlockContainer::Poem { stanzas, .. }) = stack.last_mut() {
				stanzas.push(Fb2Stanza {
					title,
					subtitle,
					lines,
				});
			}
		},
		BlockContainer::TableRow(cells) => {
			if let Some(BlockContainer::Table { rows, .. }) = stack.last_mut() {
				rows.push(cells);
			}
		},
		BlockContainer::Table { id, rows } => {
			push_block_to_parent(
				Fb2Block::Table { id, rows },
				current_body,
				stack,
				false,
			);
		},
		BlockContainer::Section(section) => match stack.last_mut() {
			Some(BlockContainer::Section(parent)) => {
				parent.content.push(Fb2Node::Section(section));
			},
			None => {
				if let Some(body) = current_body.as_mut() {
					body.sections.push(section);
				}
			},
			_ => {},
		},
	}
}

fn flush_remaining_body(
	active_leaf: &mut Option<ActiveLeaf>,
	current_body: &mut Option<Fb2Body>,
	stack: &mut Vec<BlockContainer>,
	bodies: &mut Vec<Fb2Body>,
) {
	flush_active_leaf(active_leaf, current_body, stack);
	while let Some(container) = stack.pop() {
		pop_block_container(container, current_body, stack);
	}
	if let Some(body) = current_body.take() {
		bodies.push(body);
	}
}

fn handle_body_start(
	tag: &[u8],
	e: &BytesStart<'_>,
	current_body: &mut Option<Fb2Body>,
	stack: &mut Vec<BlockContainer>,
	active_leaf: &mut Option<ActiveLeaf>,
) {
	if active_leaf.is_some() && is_body_block_start_tag(tag) {
		flush_active_leaf(active_leaf, current_body, stack);
	}

	if let Some(leaf) = active_leaf.as_mut() {
		if tag == b"image" {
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
		b"section" => {
			stack.push(BlockContainer::Section(Fb2Section {
				id: attr_by_local(e, b"id"),
				..Default::default()
			}));
		},
		b"title" => stack.push(BlockContainer::Title(Vec::new())),
		b"epigraph" => {
			stack.push(BlockContainer::Epigraph {
				id: attr_by_local(e, b"id"),
				blocks: Vec::new(),
				text_authors: Vec::new(),
			});
		},
		b"cite" => {
			stack.push(BlockContainer::Cite {
				id: attr_by_local(e, b"id"),
				blocks: Vec::new(),
				text_authors: Vec::new(),
			});
		},
		b"poem" => {
			stack.push(BlockContainer::Poem {
				id: attr_by_local(e, b"id"),
				title: Vec::new(),
				epigraphs: Vec::new(),
				stanzas: Vec::new(),
				text_authors: Vec::new(),
				date: None,
			});
		},
		b"stanza" => {
			stack.push(BlockContainer::Stanza {
				title: Vec::new(),
				subtitle: None,
				lines: Vec::new(),
			});
		},
		b"table" => {
			stack.push(BlockContainer::Table {
				id: attr_by_local(e, b"id"),
				rows: Vec::new(),
			});
		},
		b"tr" => stack.push(BlockContainer::TableRow(Vec::new())),
		_ => {
			if let Some(kind) = LeafKind::from_tag(tag) {
				*active_leaf = Some(ActiveLeaf::new(kind, e));
			} else if tag == b"image" {
				if let Some(target_id) = image_target_id(e) {
					let img = Fb2Block::Image {
						target_id,
						alt: attr_by_local(e, b"alt"),
						title: attr_by_local(e, b"title"),
					};
					push_block_to_parent(img, current_body, stack, true);
				}
			} else if tag == b"empty-line" {
				push_block_to_parent(Fb2Block::EmptyLine, current_body, stack, false);
			}
		},
	}
}

fn handle_body_empty(
	tag: &[u8],
	e: &BytesStart<'_>,
	current_body: &mut Option<Fb2Body>,
	stack: &mut [BlockContainer],
	active_leaf: &mut Option<ActiveLeaf>,
) {
	if let Some(leaf) = active_leaf.as_mut() {
		if tag == b"image" {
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
		b"empty-line" => {
			push_block_to_parent(Fb2Block::EmptyLine, current_body, stack, false);
		},
		b"image" => {
			if let Some(target_id) = image_target_id(e) {
				let img = Fb2Block::Image {
					target_id,
					alt: attr_by_local(e, b"alt"),
					title: attr_by_local(e, b"title"),
				};
				push_block_to_parent(img, current_body, stack, true);
			}
		},
		b"p" => {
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
	tag: &[u8],
	current_body: &mut Option<Fb2Body>,
	stack: &mut Vec<BlockContainer>,
	active_leaf: &mut Option<ActiveLeaf>,
) {
	if let Some(leaf) = active_leaf.as_mut() {
		if LeafKind::from_tag(tag) == Some(leaf.kind) {
			flush_active_leaf(active_leaf, current_body, stack);
			return;
		} else if let Some(inline_kind) = InlineKind::from_tag(tag) {
			leaf.end_inline(inline_kind);
			return;
		} else if is_container_end_tag(tag) {
			flush_active_leaf(active_leaf, current_body, stack);
		} else {
			return;
		}
	}

	let matches_top = matches!(
		(tag, stack.last()),
		(b"title", Some(BlockContainer::Title(_)))
			| (b"epigraph", Some(BlockContainer::Epigraph { .. }))
			| (b"cite", Some(BlockContainer::Cite { .. }))
			| (b"poem", Some(BlockContainer::Poem { .. }))
			| (b"stanza", Some(BlockContainer::Stanza { .. }))
			| (b"tr", Some(BlockContainer::TableRow(_)))
			| (b"table", Some(BlockContainer::Table { .. }))
			| (b"section", Some(BlockContainer::Section(_)))
	);

	if matches_top {
		if let Some(container) = stack.pop() {
			pop_block_container(container, current_body, stack);
		}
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

fn apply_date_to_metadata(metadata: &mut Fb2Metadata, raw: &str) {
	if let Some((y, m, d)) = parse_pdf_date(raw.trim()) {
		metadata.year = Some(y);
		metadata.month = m;
		metadata.day = d;
	}
}

fn decode_fb2_binary(
	mut bin: ActiveBinary,
	seen_paths: &mut HashSet<String>,
) -> Option<Fb2Binary> {
	let id = bin.id.trim().to_string();
	if id.is_empty() {
		return None;
	}

	bin.base64_data.retain(|c| !c.is_ascii_whitespace());
	if bin.base64_data.is_empty() {
		return None;
	}

	let data = FB2_BASE64_ENGINE.decode(bin.base64_data.as_bytes()).ok()?;
	if data.is_empty() {
		return None;
	}

	let normalized_declared = bin.mime.trim().to_ascii_lowercase();
	let ext_hint = match normalized_declared.as_str() {
		"image/jpeg" | "image/jpg" => "jpg",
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

	let prefix = &data[..data.len().min(64)];
	let content_type = ContentType::from_bytes_with_fallback(prefix, ext_hint);
	if !content_type.is_image() {
		return None;
	}
	let safe_path = unique_safe_image_path(&id, seen_paths);

	Some(Fb2Binary {
		id,
		safe_path,
		content_type,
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
	base = base.trim_matches('.').to_string();
	while base.contains("..") {
		base = base.replace("..", "_");
	}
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
	push_inlines_plain_text(inlines, &mut out);
	out
}

fn push_inlines_plain_text(inlines: &[Fb2Inline], out: &mut String) {
	for item in inlines {
		match item {
			Fb2Inline::Text(t) => out.push_str(t),
			Fb2Inline::Emphasis(c)
			| Fb2Inline::Strong(c)
			| Fb2Inline::Strikethrough(c)
			| Fb2Inline::Sub(c)
			| Fb2Inline::Sup(c)
			| Fb2Inline::Code(c)
			| Fb2Inline::Link { children: c, .. } => push_inlines_plain_text(c, out),
			Fb2Inline::Image { alt, .. } => {
				if let Some(a) = alt {
					out.push_str(a);
				}
			},
		}
	}
}

pub(crate) fn title_blocks_to_text(blocks: &[Fb2Block]) -> Option<String> {
	let parts: Vec<String> = blocks
		.iter()
		.filter_map(|b| match b {
			Fb2Block::Paragraph { inlines, .. } | Fb2Block::Subtitle { inlines, .. } => {
				let s = normalize_whitespace(&inlines_to_plain_text(inlines), false);
				(!s.is_empty()).then_some(s)
			},
			_ => None,
		})
		.collect();

	(!parts.is_empty()).then(|| parts.join(" — "))
}
