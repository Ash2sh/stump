use models::shared::image_processor_options::SupportedImageFormat;
use serde::Serialize;
use std::path::Path;
use strum::{Display, EnumString};
use tokio::task::spawn_blocking;

use crate::{CoreError, fs_utils::PathUtils};

/// [`ContentType`] is an enum that represents the HTTP content type supported by Stump
#[allow(non_camel_case_types)]
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq, Default, Display, EnumString)]
pub enum ContentType {
	#[strum(serialize = "application/xhtml+xml")]
	XHTML,
	#[strum(to_string = "application/xml", serialize = "text/xml")]
	XML,
	#[strum(serialize = "text/html")]
	HTML,
	#[strum(serialize = "text/css")]
	CSS,
	#[strum(serialize = "application/pdf")]
	PDF,
	#[strum(serialize = "application/epub+zip")]
	EPUB_ZIP,
	#[strum(serialize = "application/x-fictionbook+xml")]
	FB2,
	#[strum(serialize = "application/fb2+zip")]
	FB2_ZIP,
	#[strum(serialize = "application/zip")]
	ZIP,
	#[strum(serialize = "application/vnd.comicbook+zip")]
	COMIC_ZIP,
	#[strum(serialize = "application/vnd.rar")]
	RAR,
	#[strum(serialize = "application/vnd.comicbook-rar")]
	COMIC_RAR,
	#[strum(serialize = "image/avif")]
	AVIF,
	#[strum(serialize = "image/heif")]
	HEIF,
	#[strum(serialize = "image/png")]
	PNG,
	#[strum(serialize = "image/jpeg")]
	JPEG,
	#[strum(serialize = "image/jxl")]
	JPEG_XL,
	#[strum(serialize = "image/webp")]
	WEBP,
	#[strum(serialize = "image/gif")]
	GIF,
	#[strum(serialize = "text/plain")]
	TXT,
	#[default]
	#[strum(serialize = "unknown")]
	UNKNOWN,
}

fn infer_mime_from_bytes(bytes: &[u8]) -> Option<String> {
	infer::get(bytes).map(|infer_type| infer_type.mime_type().to_string())
}

fn infer_mime(path: &Path) -> Option<String> {
	match infer::get_from_path(path) {
		Ok(result) => {
			tracing::trace!(?path, ?result, "inferred mime");
			result.map(|infer_type| infer_type.mime_type().to_string())
		},
		Err(e) => {
			tracing::trace!(error = ?e, ?path, "infer failed");
			None
		},
	}
}

async fn infer_async_mime(path: &Path) -> Option<String> {
	let path = path.to_path_buf();
	spawn_blocking(move || infer_mime(&path))
		.await
		.ok()
		.flatten()
}

fn resolve_content_type(inferred_mime: Option<String>, path: &Path) -> ContentType {
	let ext_ct = path.naive_content_type();
	let inferred_ct = inferred_mime
		.as_deref()
		.and_then(|mime| mime.parse::<ContentType>().ok());

	match (inferred_ct, ext_ct) {
		(Some(bytes_ct), ext)
			if ext != ContentType::UNKNOWN && ext.is_subtype_of(bytes_ct) =>
		{
			ext
		},
		(Some(bytes_ct), _) => bytes_ct,
		(None, ext) => ext,
	}
}

impl ContentType {
	/// Infer the MIME type of a file extension.
	///
	/// ### Example
	/// ```no_run
	/// use stump_core::fs_utils::ContentType;
	///
	/// let content_type = ContentType::from_extension("png");
	/// assert_eq!(content_type, ContentType::PNG);
	/// ```
	pub fn from_extension(extension: &str) -> ContentType {
		match extension.to_lowercase().as_str() {
			"xhtml" => ContentType::XHTML,
			"xml" => ContentType::XML,
			"html" => ContentType::HTML,
			"css" => ContentType::CSS,
			"pdf" => ContentType::PDF,
			"epub" => ContentType::EPUB_ZIP,
			"fb2" => ContentType::FB2,
			"fb2.zip" => ContentType::FB2_ZIP,
			"zip" => ContentType::ZIP,
			"cbz" => ContentType::COMIC_ZIP,
			"rar" => ContentType::RAR,
			"cbr" => ContentType::COMIC_RAR,
			"avif" => ContentType::AVIF,
			"heif" => ContentType::HEIF,
			"png" => ContentType::PNG,
			"jpg" => ContentType::JPEG,
			"jpeg" => ContentType::JPEG,
			"jxl" => ContentType::JPEG_XL,
			"webp" => ContentType::WEBP,
			"gif" => ContentType::GIF,
			"txt" => ContentType::TXT,
			"opf" | "ncx" => ContentType::XML,
			_ => ContentType::UNKNOWN,
		}
	}

	/// Infer the MIME type of a file using the [`infer`] crate. If the MIME type cannot be inferred,
	/// then the file extension is used to determine the content type.
	///
	/// ### Example
	/// ```no_run
	/// use stump_core::fs_utils::ContentType;
	///
	/// let content_type = ContentType::from_file("test.png");
	/// assert_eq!(content_type, ContentType::PNG);
	/// ```
	pub fn from_file(file_path: &str) -> ContentType {
		let path = Path::new(file_path);
		ContentType::from_path(path)
	}

	/// Infer the MIME type of a [`Vec`] of bytes using the [`infer`] crate. If the MIME type cannot be
	/// inferred, then the content type is set to [`ContentType::UNKNOWN`].
	///
	/// ### Example
	/// ```no_run
	/// use stump_core::fs_utils::ContentType;
	///
	/// let buf = [0xFF, 0xD8, 0xFF, 0xAA];
	/// let content_type = ContentType::from_bytes(&buf);
	/// assert_eq!(content_type, ContentType::JPEG);
	/// ```
	pub fn from_bytes(bytes: &[u8]) -> ContentType {
		infer_mime_from_bytes(bytes)
			.map(|mime| mime.parse().unwrap_or_default())
			.unwrap_or_default()
	}

	/// Infer the MIME type of a [`Vec`] of bytes using the [`infer`] crate. If the MIME type cannot be
	/// inferred, then the extension is used to determine the content type.
	///
	/// ### Example
	/// ```no_run
	/// use stump_core::fs_utils::ContentType;
	///
	/// // This is NOT a valid PNG buff
	/// let buf = [0xFF, 0xD8, 0xBB, 0xBB];
	/// let content_type = ContentType::from_bytes_with_fallback(&buf, "png");
	/// assert_eq!(content_type, ContentType::PNG);
	/// ```
	pub fn from_bytes_with_fallback(bytes: &[u8], extension: &str) -> ContentType {
		let from_bytes = infer_mime_from_bytes(bytes)
			.map(|mime| mime.parse::<ContentType>().unwrap_or_default());
		let from_ext = ContentType::from_extension(extension);

		match (from_bytes, from_ext) {
			// if the ext is more semantically correct (e.g., ebooks are zips but should be identified more specifically)
			// then we prefer that over the byte detection.
			(Some(bytes_ct), ext_ct)
				if ext_ct != ContentType::UNKNOWN && ext_ct.is_subtype_of(bytes_ct) =>
			{
				tracing::trace!(
					?bytes_ct,
					?ext_ct,
					?extension,
					"Extension provides more specific type than byte detection, using extension"
				);
				ext_ct
			},
			(Some(bytes_ct), _) => bytes_ct,
			(None, ext_ct) if ext_ct != ContentType::UNKNOWN => {
				tracing::warn!(
					?bytes,
					?extension,
					"Failed to infer content type from bytes, falling back to extension"
				);
				ext_ct
			},
			_ => {
				tracing::warn!(
					?bytes,
					?extension,
					"Failed to infer content type from both bytes and extension"
				);
				ContentType::UNKNOWN
			},
		}
	}

	/// Infer the MIME type of a [Path] using the [infer] crate. If the MIME type cannot be inferred,
	/// then the extension of the path is used to determine the content type.
	///
	/// ### Example
	/// ```no_run
	/// use stump_core::fs_utils::ContentType;
	/// use std::path::Path;
	///
	/// let path = Path::new("test.png");
	/// let content_type = ContentType::from_path(path);
	/// assert_eq!(content_type, ContentType::PNG);
	/// ```
	pub fn from_path(path: &Path) -> ContentType {
		resolve_content_type(infer_mime(path), path)
	}

	pub async fn from_path_async(path: &Path) -> ContentType {
		resolve_content_type(infer_async_mime(path).await, path)
	}

	/// Returns the string representation of the MIME type.
	pub fn mime_type(&self) -> String {
		self.to_string()
	}

	/// Returns true if the content type is an image.
	///
	/// ## Example
	/// ```no_run
	/// use stump_core::fs_utils::ContentType;
	///
	/// let content_type = ContentType::PNG;
	/// assert!(content_type.is_image());
	///
	/// let content_type = ContentType::XHTML;
	/// assert!(!content_type.is_image());
	/// ```
	pub fn is_image(&self) -> bool {
		self.to_string().starts_with("image")
	}

	/// Returns true if the content type is in accordance with the OPDS 1.2 specification.
	/// This includes PNG, JPEG, and GIF images.
	///
	/// ## Example
	///
	/// ```no_run
	/// use stump_core::fs_utils::ContentType;
	///
	/// let content_type = ContentType::PNG;
	/// assert!(content_type.is_opds_legacy_image());
	/// ```
	pub fn is_opds_legacy_image(&self) -> bool {
		matches!(
			self,
			ContentType::PNG | ContentType::JPEG | ContentType::GIF
		)
	}

	/// Returns true if the content type is a decodable image. A decodable image is an image that
	/// can be decoded by the `image` crate or by a custom image processor in Stump.
	///
	/// See https://github.com/image-rs/image?tab=readme-ov-file#supported-image-formats
	///
	/// ## Example
	///
	/// ```no_run
	/// use stump_core::fs_utils::ContentType;
	///
	/// let content_type = ContentType::PNG;
	/// assert!(content_type.is_decodable_image());
	/// ```
	pub fn is_decodable_image(&self) -> bool {
		matches!(
			self,
			ContentType::PNG | ContentType::JPEG | ContentType::WEBP | ContentType::GIF
		)
	}

	/// Returns true if the content type is a ZIP archive.
	///
	/// ## Example
	///
	/// ```no_run
	/// use stump_core::fs_utils::ContentType;
	///
	/// let content_type = ContentType::ZIP;
	/// assert!(content_type.is_zip());
	/// ```
	pub fn is_zip(&self) -> bool {
		self == &ContentType::ZIP || self == &ContentType::COMIC_ZIP
	}

	/// Returns true if `self` is a more specific variant of the given `parent` type,
	/// e.g. an EPUB or CBZ file are both ZIP files
	pub fn is_subtype_of(self, parent: ContentType) -> bool {
		matches!(
			(self, parent),
			(ContentType::EPUB_ZIP, ContentType::ZIP)
				| (ContentType::FB2_ZIP, ContentType::ZIP)
				| (ContentType::FB2, ContentType::XML)
				| (ContentType::COMIC_ZIP, ContentType::ZIP)
				| (ContentType::COMIC_RAR, ContentType::RAR)
		)
	}

	/// Returns true if the content type is a RAR archive.
	///
	/// ## Example
	///
	/// ```no_run
	/// use stump_core::fs_utils::ContentType;
	///
	/// let content_type = ContentType::RAR;
	/// assert!(content_type.is_rar());
	/// ```
	pub fn is_rar(&self) -> bool {
		self == &ContentType::RAR || self == &ContentType::COMIC_RAR
	}

	/// Returns true if the content type is an EPUB archive.
	///
	/// ## Example
	///
	/// ```no_run
	/// use stump_core::fs_utils::ContentType;
	///
	/// let content_type = ContentType::EPUB_ZIP;
	/// assert!(content_type.is_epub());
	/// ```
	pub fn is_epub(&self) -> bool {
		self == &ContentType::EPUB_ZIP
	}

	/// Returns true if the content type is FictionBook (`.fb2` or `.fb2.zip`).
	pub fn is_fb2(&self) -> bool {
		matches!(self, ContentType::FB2 | ContentType::FB2_ZIP)
	}

	/// Returns true if the content type is a reflowable ebook format (EPUB or FB2).
	pub fn is_ebook(&self) -> bool {
		self.is_epub() || self.is_fb2()
	}

	/// Returns the file extension of the content type. If the content type is unknown, then an
	/// empty string is returned.
	pub fn extension(&self) -> &str {
		match self {
			ContentType::XHTML => "xhtml",
			ContentType::XML => "xml",
			ContentType::HTML => "html",
			ContentType::CSS => "css",
			ContentType::PDF => "pdf",
			ContentType::EPUB_ZIP => "epub",
			ContentType::FB2 => "fb2",
			ContentType::FB2_ZIP => "fb2.zip",
			ContentType::ZIP => "zip",
			ContentType::COMIC_ZIP => "cbz",
			ContentType::RAR => "rar",
			ContentType::COMIC_RAR => "cbr",
			ContentType::HEIF => "heif",
			ContentType::PNG => "png",
			ContentType::JPEG => "jpg",
			ContentType::JPEG_XL => "jxl",
			ContentType::WEBP => "webp",
			ContentType::AVIF => "avif",
			ContentType::GIF => "gif",
			ContentType::TXT => "txt",
			ContentType::UNKNOWN => "",
		}
	}
}

// TODO(reorg): move?
// TODO(339): Support JpegXl and Avif
impl From<SupportedImageFormat> for ContentType {
	fn from(format: SupportedImageFormat) -> Self {
		match format {
			SupportedImageFormat::Jpeg => ContentType::JPEG,
			SupportedImageFormat::Png => ContentType::PNG,
			SupportedImageFormat::Webp => ContentType::WEBP,
		}
	}
}

impl TryFrom<ContentType> for image::ImageFormat {
	type Error = CoreError;

	fn try_from(value: ContentType) -> Result<Self, Self::Error> {
		/// Internal helper function to reduce code duplication
		fn unsupported_error(unsupported_type: &str) -> CoreError {
			CoreError::InternalError(format!(
				"Cannot convert {} into image::ImageFormat, not supported.",
				unsupported_type
			))
		}

		// Match values that are compatible with the image crate. Other values should return
		// an error.
		match value {
			ContentType::AVIF => Err(unsupported_error("ContentType::AVIF")),
			ContentType::HEIF => Err(unsupported_error("ContentType::HEIF")),
			ContentType::PNG => Ok(image::ImageFormat::Png),
			ContentType::JPEG => Ok(image::ImageFormat::Jpeg),
			ContentType::JPEG_XL => Err(unsupported_error("ContentType::JPEG_XL")),
			ContentType::WEBP => Ok(image::ImageFormat::WebP),
			ContentType::GIF => Ok(image::ImageFormat::Gif),
			ContentType::XHTML => Err(unsupported_error("ContentType::XHTML")),
			ContentType::XML => Err(unsupported_error("ContentType::XML")),
			ContentType::HTML => Err(unsupported_error("ContentType::HTML")),
			ContentType::CSS => Err(unsupported_error("ContentType::CSS")),
			ContentType::PDF => Err(unsupported_error("ContentType::PDF")),
			ContentType::EPUB_ZIP => Err(unsupported_error("ContentType::EPUB_ZIP")),
			ContentType::FB2 => Err(unsupported_error("ContentType::FB2")),
			ContentType::FB2_ZIP => Err(unsupported_error("ContentType::FB2_ZIP")),
			ContentType::ZIP => Err(unsupported_error("ContentType::ZIP")),
			ContentType::COMIC_ZIP => Err(unsupported_error("ContentType::COMIC_ZIP")),
			ContentType::RAR => Err(unsupported_error("ContentType::RAR")),
			ContentType::COMIC_RAR => Err(unsupported_error("ContentType::COMIC_RAR")),
			ContentType::TXT => Err(unsupported_error("ContentType::TXT")),
			ContentType::UNKNOWN => Err(unsupported_error("ContentType::UNKNOWN")),
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn test_content_type_from_extension() {
		assert_eq!(ContentType::from_extension("xhtml"), ContentType::XHTML);
		assert_eq!(ContentType::from_extension("xml"), ContentType::XML);
		assert_eq!(ContentType::from_extension("html"), ContentType::HTML);
		assert_eq!(ContentType::from_extension("pdf"), ContentType::PDF);
		assert_eq!(ContentType::from_extension("epub"), ContentType::EPUB_ZIP);
		assert_eq!(ContentType::from_extension("fb2"), ContentType::FB2);
		assert_eq!(ContentType::from_extension("fb2.zip"), ContentType::FB2_ZIP);
		assert_eq!(ContentType::from_extension("zip"), ContentType::ZIP);
		assert_eq!(ContentType::from_extension("cbz"), ContentType::COMIC_ZIP);
		assert_eq!(ContentType::from_extension("rar"), ContentType::RAR);
		assert_eq!(ContentType::from_extension("cbr"), ContentType::COMIC_RAR);
		assert_eq!(ContentType::from_extension("png"), ContentType::PNG);
		assert_eq!(ContentType::from_extension("jpg"), ContentType::JPEG);
		assert_eq!(ContentType::from_extension("jpeg"), ContentType::JPEG);
		assert_eq!(ContentType::from_extension("webp"), ContentType::WEBP);
		assert_eq!(ContentType::from_extension("avif"), ContentType::AVIF);
		assert_eq!(ContentType::from_extension("gif"), ContentType::GIF);
		assert_eq!(ContentType::from_extension("txt"), ContentType::TXT);
		assert_eq!(ContentType::from_extension("opf"), ContentType::XML);
		assert_eq!(ContentType::from_extension("ncx"), ContentType::XML);
		assert_eq!(ContentType::from_extension("unknown"), ContentType::UNKNOWN);
	}

	#[test]
	fn test_content_type_from_file() {
		assert_eq!(ContentType::from_file("test.xhtml"), ContentType::XHTML);
		assert_eq!(ContentType::from_file("test.xml"), ContentType::XML);
		assert_eq!(ContentType::from_file("test.html"), ContentType::HTML);
		assert_eq!(ContentType::from_file("test.pdf"), ContentType::PDF);
		assert_eq!(ContentType::from_file("test.epub"), ContentType::EPUB_ZIP);
		assert_eq!(ContentType::from_file("test.zip"), ContentType::ZIP);
		assert_eq!(ContentType::from_file("test.cbz"), ContentType::COMIC_ZIP);
		assert_eq!(ContentType::from_file("test.rar"), ContentType::RAR);
		assert_eq!(ContentType::from_file("test.cbr"), ContentType::COMIC_RAR);
		assert_eq!(ContentType::from_file("test.png"), ContentType::PNG);
		assert_eq!(ContentType::from_file("test.jpg"), ContentType::JPEG);
		assert_eq!(ContentType::from_file("test.jpeg"), ContentType::JPEG);
		assert_eq!(ContentType::from_file("test.webp"), ContentType::WEBP);
		assert_eq!(ContentType::from_file("test.avif"), ContentType::AVIF);
		assert_eq!(ContentType::from_file("test.gif"), ContentType::GIF);
		assert_eq!(ContentType::from_file("test.txt"), ContentType::TXT);
		assert_eq!(ContentType::from_file("test.unknown"), ContentType::UNKNOWN);
	}

	#[test]
	fn test_content_type_from_bytes() {
		let buf = [0xFF, 0xD8, 0xFF, 0xAA];
		assert_eq!(ContentType::from_bytes(&buf), ContentType::JPEG);
	}

	#[test]
	fn test_content_type_from_bytes_with_fallback() {
		let buf = [0xFF, 0xD8, 0xBB, 0xBB]; // Not a valid PNG buffer
		assert_eq!(
			ContentType::from_bytes_with_fallback(&buf, "png"),
			ContentType::PNG
		);
	}

	#[test]
	fn test_content_type_from_path() {
		let path = Path::new("test.xhtml");
		assert_eq!(ContentType::from_path(path), ContentType::XHTML);

		let path = Path::new("test.xml");
		assert_eq!(ContentType::from_path(path), ContentType::XML);

		let path = Path::new("test.html");
		assert_eq!(ContentType::from_path(path), ContentType::HTML);

		let path = Path::new("test.pdf");
		assert_eq!(ContentType::from_path(path), ContentType::PDF);

		let path = Path::new("test.epub");
		assert_eq!(ContentType::from_path(path), ContentType::EPUB_ZIP);

		let path = Path::new("test.zip");
		assert_eq!(ContentType::from_path(path), ContentType::ZIP);

		let path = Path::new("test.cbz");
		assert_eq!(ContentType::from_path(path), ContentType::COMIC_ZIP);

		let path = Path::new("test.rar");
		assert_eq!(ContentType::from_path(path), ContentType::RAR);

		let path = Path::new("test.cbr");
		assert_eq!(ContentType::from_path(path), ContentType::COMIC_RAR);

		let path = Path::new("test.png");
		assert_eq!(ContentType::from_path(path), ContentType::PNG);

		let path = Path::new("test.jpg");
		assert_eq!(ContentType::from_path(path), ContentType::JPEG);

		let path = Path::new("test.jpeg");
		assert_eq!(ContentType::from_path(path), ContentType::JPEG);

		let path = Path::new("test.webp");
		assert_eq!(ContentType::from_path(path), ContentType::WEBP);

		let path = Path::new("test.avif");
		assert_eq!(ContentType::from_path(path), ContentType::AVIF);

		let path = Path::new("test.gif");
		assert_eq!(ContentType::from_path(path), ContentType::GIF);

		let path = Path::new("test.txt");
		assert_eq!(ContentType::from_path(path), ContentType::TXT);

		let path = Path::new("test.unknown");
		assert_eq!(ContentType::from_path(path), ContentType::UNKNOWN);
	}

	#[test]
	fn test_content_type_mime_type() {
		assert_eq!(
			ContentType::XHTML.mime_type(),
			"application/xhtml+xml".to_string()
		);
		assert_eq!(ContentType::XML.mime_type(), "application/xml".to_string());
		assert_eq!(ContentType::HTML.mime_type(), "text/html".to_string());
		assert_eq!(ContentType::PDF.mime_type(), "application/pdf".to_string());
		assert_eq!(
			ContentType::EPUB_ZIP.mime_type(),
			"application/epub+zip".to_string()
		);
		assert_eq!(ContentType::ZIP.mime_type(), "application/zip".to_string());
		assert_eq!(
			ContentType::COMIC_ZIP.mime_type(),
			"application/vnd.comicbook+zip".to_string()
		);
		assert_eq!(
			ContentType::RAR.mime_type(),
			"application/vnd.rar".to_string()
		);
		assert_eq!(
			ContentType::COMIC_RAR.mime_type(),
			"application/vnd.comicbook-rar".to_string()
		);
		assert_eq!(ContentType::PNG.mime_type(), "image/png".to_string());
		assert_eq!(ContentType::JPEG.mime_type(), "image/jpeg".to_string());
		assert_eq!(ContentType::WEBP.mime_type(), "image/webp".to_string());
		assert_eq!(ContentType::AVIF.mime_type(), "image/avif".to_string());
		assert_eq!(ContentType::GIF.mime_type(), "image/gif".to_string());
		assert_eq!(ContentType::TXT.mime_type(), "text/plain".to_string());
		assert_eq!(ContentType::UNKNOWN.mime_type(), "unknown".to_string());
	}

	#[test]
	fn test_content_type_is_image() {
		// Images
		assert!(ContentType::AVIF.is_image());
		assert!(ContentType::HEIF.is_image());
		assert!(ContentType::PNG.is_image());
		assert!(ContentType::JPEG.is_image());
		assert!(ContentType::JPEG_XL.is_image());
		assert!(ContentType::WEBP.is_image());
		assert!(ContentType::AVIF.is_image());
		assert!(ContentType::GIF.is_image());
		assert!(!ContentType::XHTML.is_image());

		// Not images
		assert!(!ContentType::XHTML.is_image());
		assert!(!ContentType::XML.is_image());
		assert!(!ContentType::HTML.is_image());
		assert!(!ContentType::PDF.is_image());
		assert!(!ContentType::EPUB_ZIP.is_image());
		assert!(!ContentType::ZIP.is_image());
		assert!(!ContentType::COMIC_ZIP.is_image());
		assert!(!ContentType::RAR.is_image());
		assert!(!ContentType::COMIC_RAR.is_image());
		assert!(!ContentType::TXT.is_image());
		assert!(!ContentType::UNKNOWN.is_image());
	}

	#[test]
	fn test_content_type_is_opds_legacy_image() {
		// Is an OPDS 1.2 legacy image
		assert!(ContentType::PNG.is_opds_legacy_image());
		assert!(ContentType::JPEG.is_opds_legacy_image());
		assert!(ContentType::GIF.is_opds_legacy_image());

		// Not an OPDS 1.2 legacy image
		assert!(!ContentType::WEBP.is_opds_legacy_image());
		assert!(!ContentType::JPEG_XL.is_opds_legacy_image());
		assert!(!ContentType::AVIF.is_opds_legacy_image());
	}

	#[test]
	fn test_content_type_is_zip() {
		// ZIP archives
		assert!(ContentType::ZIP.is_zip());
		assert!(ContentType::COMIC_ZIP.is_zip());
		// Not ZIP archives
		assert!(!ContentType::RAR.is_zip());
		assert!(!ContentType::COMIC_RAR.is_zip());
	}

	#[test]
	fn test_content_type_is_rar() {
		// RAR archives
		assert!(ContentType::RAR.is_rar());
		assert!(ContentType::COMIC_RAR.is_rar());
		// Not RAR archives
		assert!(!ContentType::ZIP.is_rar());
		assert!(!ContentType::COMIC_ZIP.is_rar());
	}

	#[test]
	fn test_content_type_is_epub() {
		// EPUB archives
		assert!(ContentType::EPUB_ZIP.is_epub());
		// Not EPUB archives
		assert!(!ContentType::ZIP.is_epub());
		assert!(!ContentType::COMIC_ZIP.is_epub());
	}

	#[test]
	fn test_content_type_fb2() {
		use std::io::Write;

		assert!(ContentType::FB2.is_fb2());
		assert!(ContentType::FB2_ZIP.is_fb2());
		assert!(ContentType::FB2.is_ebook());
		assert!(ContentType::FB2_ZIP.is_ebook());
		assert!(!ContentType::FB2.is_image());
		assert!(!ContentType::FB2_ZIP.is_image());
		assert_eq!(
			ContentType::FB2.mime_type(),
			"application/x-fictionbook+xml"
		);
		assert_eq!(ContentType::FB2_ZIP.mime_type(), "application/fb2+zip");
		assert_eq!(ContentType::CSS.mime_type(), "text/css");
		assert_eq!(ContentType::CSS.extension(), "css");
		assert_eq!("text/xml".parse::<ContentType>().unwrap(), ContentType::XML);
		assert_eq!(ContentType::XML.mime_type(), "application/xml");
		assert_eq!(ContentType::FB2.extension(), "fb2");
		assert_eq!(ContentType::FB2_ZIP.extension(), "fb2.zip");

		let dir = tempfile::tempdir().unwrap();
		let xml_fb2 = dir.path().join("sample.fb2");
		std::fs::write(&xml_fb2, b"<?xml version=\"1.0\"?><FictionBook/>").unwrap();
		assert_eq!(ContentType::from_path(&xml_fb2), ContentType::FB2);

		let bom_fb2 = dir.path().join("bom.fb2");
		std::fs::write(
			&bom_fb2,
			b"\xEF\xBB\xBF<?xml version=\"1.0\"?><FictionBook/>",
		)
		.unwrap();
		assert_eq!(ContentType::from_path(&bom_fb2), ContentType::FB2);

		let spoofed_fb2 = dir.path().join("spoofed.fb2");
		std::fs::write(&spoofed_fb2, b"\x89PNG\r\n\x1a\n").unwrap();
		assert_eq!(ContentType::from_path(&spoofed_fb2), ContentType::PNG);

		let fb2_zip = dir.path().join("sample.fb2.zip");
		{
			let f = std::fs::File::create(&fb2_zip).unwrap();
			let mut z = zip::ZipWriter::new(f);
			z.start_file("sample.fb2", zip::write::FileOptions::<()>::default())
				.unwrap();
			z.write_all(b"<?xml version=\"1.0\"?><FictionBook/>")
				.unwrap();
			z.finish().unwrap();
		}
		assert_eq!(ContentType::from_path(&fb2_zip), ContentType::FB2_ZIP);
	}
}
