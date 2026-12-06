use std::{ffi::OsStr, path::Path};

use crate::fs_utils::ContentType;

pub trait IsImage {
	fn is_image(&self) -> bool;
}

pub trait OsStrUtils {
	fn try_to_string(&self) -> Option<String>;
}

impl OsStrUtils for OsStr {
	fn try_to_string(&self) -> Option<String> {
		self.to_str().map(ToString::to_string)
	}
}

pub struct FileParts {
	pub file_name: String,
	pub file_stem: String,
	pub extension: String,
}

pub trait PathUtils {
	/// Returns the file name, file stem, and extension of the file.
	fn file_parts(&self) -> FileParts;
	/// Returns the result of `infer::get_from_path`.
	fn infer_kind(&self) -> std::io::Result<Option<infer::Type>>;
	/// Returns the content type of the file based on the extension.
	fn naive_content_type(&self) -> ContentType;
	/// Returns true if the file is hidden (i.e. starts with a dot). Also checks for
	/// files within a __MACOSX directory.
	fn is_hidden_file(&self) -> bool;
	/// Returns true if the file is supported by Stump.
	fn is_default_ignored(&self) -> bool;
	/// Returns true if the file is an image.
	fn is_supported(&self) -> bool;
	/// Returns true if the file is an image.
	fn is_image(&self) -> bool;
	/// Returns `true` if `self` has a compound `.fb2.zip` filename (case-insensitive)
	/// with a non-empty stem before `.fb2.zip`.
	fn is_fb2_zip_path(&self) -> bool;
	/// Returns `true` if `self` points to an `.fb2` or `.fb2.zip` file (case-insensitive).
	fn is_fb2_path(&self) -> bool;
}

impl PathUtils for Path {
	fn file_parts(&self) -> FileParts {
		let file_name = self
			.file_name()
			.and_then(OsStrUtils::try_to_string)
			.unwrap_or_else(|| {
				tracing::warn!(path = ?self, "Failed to get file name");
				String::default()
			});

		if self.is_fb2_zip_path() {
			let stem_len = file_name.len().saturating_sub(".fb2.zip".len());
			let file_stem = file_name.get(..stem_len).unwrap_or(&file_name).to_string();
			return FileParts {
				file_name,
				file_stem,
				extension: "fb2.zip".to_string(),
			};
		}

		let file_stem = self
			.file_stem()
			.and_then(OsStrUtils::try_to_string)
			.unwrap_or_else(|| {
				tracing::warn!(path = ?self, "Failed to get file stem");
				String::default()
			});
		let extension = self
			.extension()
			.and_then(OsStrUtils::try_to_string)
			.unwrap_or_default();

		FileParts {
			file_name,
			file_stem,
			extension,
		}
	}

	/// Returns the result of `infer::get_from_path`.
	fn infer_kind(&self) -> std::io::Result<Option<infer::Type>> {
		infer::get_from_path(self)
	}

	fn naive_content_type(&self) -> ContentType {
		if self.is_fb2_zip_path() {
			return ContentType::FB2_ZIP;
		}

		let extension = self
			.extension()
			.and_then(|e| e.to_str())
			.unwrap_or_default();

		if extension.is_empty() {
			return ContentType::UNKNOWN;
		}

		ContentType::from_extension(extension)
	}

	/// Returns true if the file is hidden (i.e. starts with a dot).
	fn is_hidden_file(&self) -> bool {
		// If the file is contained inside of a __MACOSX directory, assume it is hidden.
		// We don't want to deal with these files.
		if self.starts_with("__MACOSX") {
			return true;
		}

		let file_name = self
			.file_name()
			.and_then(OsStrUtils::try_to_string)
			.unwrap_or_else(|| {
				tracing::warn!(path = ?self, "Failed to get file name");
				String::default()
			});

		file_name.starts_with('.')
	}

	// TODO(327): Remove infer usage
	/// Returns true if the file is a supported media file. This is a strict check when
	/// infer can determine the file type, and a loose extension-based check when infer cannot.
	fn is_supported(&self) -> bool {
		let content_type = ContentType::from_path(self);
		content_type != ContentType::UNKNOWN
			&& !content_type.is_image()
			&& content_type != ContentType::CSS
	}

	/// Returns true when the scanner should not persist the file to the database.
	/// First checks if the file is hidden (i.e. starts with a dot), then checks if
	/// the file is supported by Stump.
	fn is_default_ignored(&self) -> bool {
		if self.is_hidden_file() {
			return true;
		}

		!self.is_supported()
	}

	/// Returns true if the file is an image. This is a naive check based on the extension.
	fn is_image(&self) -> bool {
		self.naive_content_type().is_image()
	}

	fn is_fb2_zip_path(&self) -> bool {
		let Some(name) = self.file_name().and_then(|n| n.to_str()) else {
			return false;
		};
		const SUFFIX: &[u8] = b".fb2.zip";
		name.len() > SUFFIX.len()
			&& name.as_bytes()[name.len() - SUFFIX.len()..].eq_ignore_ascii_case(SUFFIX)
	}

	fn is_fb2_path(&self) -> bool {
		self.is_fb2_zip_path()
			|| self
				.extension()
				.and_then(|e| e.to_str())
				.is_some_and(|ext| ext.eq_ignore_ascii_case("fb2"))
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn test_is_fb2_path_variants() {
		assert!(Path::new("/books/novel.fb2").is_fb2_path());
		assert!(Path::new("/books/Novel.FB2").is_fb2_path());
		assert!(Path::new("/books/novel.fb2.zip").is_fb2_path());
		assert!(Path::new("/books/Novel.FB2.ZIP").is_fb2_path());
		assert!(Path::new("novel.fb2.zip").is_fb2_zip_path());
		assert!(!Path::new(".fb2.zip").is_fb2_zip_path());
		assert!(!Path::new("novel.fb2").is_fb2_zip_path());
		assert!(!Path::new("novel.zip").is_fb2_path());
		assert!(!Path::new("novel.epub").is_fb2_path());
	}

	#[test]
	fn test_css_is_not_supported_media() {
		assert!(!Path::new("style.css").is_supported());
		assert!(Path::new("style.css").is_default_ignored());
	}

	#[test]
	fn test_file_parts_fb2_zip() {
		let parts = Path::new("/library/Война и мир.FB2.ZIP").file_parts();
		assert_eq!(parts.file_name, "Война и мир.FB2.ZIP");
		assert_eq!(parts.file_stem, "Война и мир");
		assert_eq!(parts.extension, "fb2.zip");

		let fb2_parts = Path::new("/library/story.fb2").file_parts();
		assert_eq!(fb2_parts.file_stem, "story");
		assert_eq!(fb2_parts.extension, "fb2");
	}

	#[test]
	fn test_naive_content_type_fb2() {
		assert_eq!(Path::new("book.fb2").naive_content_type(), ContentType::FB2);
		assert_eq!(
			Path::new("book.fb2.zip").naive_content_type(),
			ContentType::FB2_ZIP
		);
		assert_eq!(Path::new("book.zip").naive_content_type(), ContentType::ZIP);
	}
}
