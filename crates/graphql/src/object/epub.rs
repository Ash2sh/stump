use crate::data::{AuthContext, CoreContext};
use async_graphql::{ComplexObject, Context, Result, SimpleObject};
use epub::doc::{EpubDoc, NavPoint};
use models::entity::{bookmark, media, media_annotation};
use sea_orm::prelude::*;
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek};
use std::{collections::HashMap, path::PathBuf};
use stump_core::fs_utils::PathUtils;

use super::bookmark::Bookmark;
use super::media::Media;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EpubContent {
	label: String,
	content: PathBuf,
	children: Vec<EpubContent>,
	play_order: u32,
}

impl From<NavPoint> for EpubContent {
	fn from(nav_point: NavPoint) -> EpubContent {
		EpubContent {
			label: nav_point.label,
			content: nav_point.content,
			children: nav_point
				.children
				.into_iter()
				.map(EpubContent::from)
				.collect(),
			play_order: nav_point.play_order.unwrap_or(0) as u32,
		}
	}
}

#[derive(Debug, Clone, SimpleObject)]
pub struct SpineItem {
	pub idref: String,
	pub id: Option<String>,
	pub properties: Option<String>,
	pub linear: bool,
}

#[derive(Debug, Clone, SimpleObject)]
#[graphql(complex)]
pub struct Epub {
	pub media_id: String,
	pub spine: Vec<SpineItem>,
	pub resources: HashMap<String, (String, String)>,
	// Note: Not using [EpubContent] since it is recursive and selections would be a nightmare
	pub toc: Vec<String>,
	pub metadata: HashMap<String, Vec<String>>,
	pub root_base: String,
	pub root_file: String,
	pub extra_css: Vec<String>,
}

impl Epub {
	fn try_from_with_epub<R: Read + Seek>(
		ident: media::MediaIdentSelect,
		epub_file: EpubDoc<R>,
	) -> Result<Self> {
		// convert path buf to string, return error if any path fails to serialize
		let resources_serialized = epub_file
			.resources
			.into_iter()
			.map(|(k, v)| {
				Ok((
					k,
					(v.path.to_str().ok_or("Invalid path")?.to_string(), v.mime),
				))
			})
			.collect::<Result<HashMap<String, (String, String)>>>()?;

		// serialize toc to string, return error if any path fails to serialize
		let toc_serialized = epub_file
			.toc
			.into_iter()
			.map(|x| Ok(serde_json::to_string(&EpubContent::from(x))?))
			.collect::<Result<Vec<String>>>()?;

		let spine = epub_file
			.spine
			.into_iter()
			.map(|x| SpineItem {
				idref: x.idref,
				id: x.id,
				properties: x.properties,
				linear: x.linear,
			})
			.collect();

		let metadata_map = epub_file.metadata.into_iter().fold(
			HashMap::new(),
			|mut map: HashMap<String, Vec<String>>, item| {
				map.entry(item.property).or_default().push(item.value);
				map
			},
		);

		Ok(Self {
			media_id: ident.id,
			spine,
			resources: resources_serialized,
			toc: toc_serialized,
			metadata: metadata_map,
			root_base: epub_file
				.root_base
				.to_str()
				.ok_or("Invalid path")?
				.to_string(),
			root_file: epub_file
				.root_file
				.to_str()
				.ok_or("Invalid path")?
				.to_string(),
			extra_css: epub_file.extra_css,
		})
	}

	pub fn try_from(ident: media::MediaIdentSelect) -> Result<Self> {
		let path = std::path::Path::new(ident.path.as_str());
		if path.is_fb2_path() {
			return Self::try_from_fb2(ident);
		}

		let epub_file = EpubDoc::new(ident.path.as_str()).map_err(|e| {
			tracing::error!("Error parsing epub file: {:?}", e);
			"Error parsing epub file"
		})?;
		Self::try_from_with_epub(ident, epub_file)
	}

	fn try_from_fb2(ident: media::MediaIdentSelect) -> Result<Self> {
		let pub_doc = stump_core::media::processor::fb2::load_fb2_publication(
			std::path::Path::new(ident.path.as_str()),
		)
		.map_err(|e| {
			tracing::error!("Error parsing fb2 file: {:?}", e);
			"Error parsing fb2 file"
		})?;

		let spine = pub_doc
			.chapters
			.iter()
			.map(|ch| SpineItem {
				idref: ch.id.clone(),
				id: Some(ch.id.clone()),
				properties: None,
				linear: true,
			})
			.collect();

		let mut resources =
			HashMap::with_capacity(pub_doc.chapters.len() + pub_doc.resources.len() + 1);
		for ch in &pub_doc.chapters {
			resources.insert(
				ch.id.clone(),
				(ch.package_path.clone(), "application/xhtml+xml".to_string()),
			);
		}
		for (res_path, res) in &pub_doc.resources {
			resources.insert(
				res_path.clone(),
				(res_path.clone(), res.content_type.mime_type()),
			);
		}
		resources.insert(
			stump_core::media::processor::fb2::FB2_STYLESHEET_PATH.to_string(),
			(
				stump_core::media::processor::fb2::FB2_STYLESHEET_PATH.to_string(),
				"text/css".to_string(),
			),
		);

		let mut play_order = 0u32;
		let toc = pub_doc
			.toc
			.iter()
			.map(|entry| {
				let content = fb2_toc_to_epub_content(entry, &mut play_order);
				serde_json::to_string(&content).map_err(|e| e.into())
			})
			.collect::<Result<Vec<String>>>()?;

		let mut metadata: HashMap<String, Vec<String>> = HashMap::new();
		if let Some(ref title) = pub_doc.metadata.title {
			metadata.insert("title".to_string(), vec![title.clone()]);
		}
		if !pub_doc.metadata.authors.is_empty() {
			metadata.insert("creator".to_string(), pub_doc.metadata.authors.clone());
		}
		if let Some(ref lang) = pub_doc.metadata.language {
			metadata.insert("language".to_string(), vec![lang.clone()]);
		}
		if let Some(ref desc) = pub_doc.metadata.annotation {
			metadata.insert("description".to_string(), vec![desc.clone()]);
		}
		if let Some(ref publisher) = pub_doc.metadata.publisher {
			metadata.insert("publisher".to_string(), vec![publisher.clone()]);
		}
		if let Some(id) = pub_doc
			.metadata
			.document_id
			.as_ref()
			.or(pub_doc.metadata.isbn.as_ref())
		{
			metadata.insert("identifier".to_string(), vec![id.clone()]);
		}

		Ok(Self {
			media_id: ident.id,
			spine,
			resources,
			toc,
			metadata,
			root_base: String::new(),
			root_file: String::new(),
			extra_css: Vec::new(),
		})
	}
}

fn fb2_toc_to_epub_content(
	entry: &stump_core::media::processor::fb2::Fb2TocEntry,
	play_order: &mut u32,
) -> EpubContent {
	let current_order = *play_order;
	*play_order += 1;
	let children = entry
		.children
		.iter()
		.map(|c| fb2_toc_to_epub_content(c, play_order))
		.collect();
	EpubContent {
		label: entry.label.clone(),
		content: PathBuf::from(&entry.href),
		children,
		play_order: current_order,
	}
}

#[ComplexObject]
impl Epub {
	async fn annotations(
		&self,
		ctx: &Context<'_>,
	) -> Result<Vec<media_annotation::Model>> {
		let user_id = ctx.data::<AuthContext>()?.id();
		let media_id = self.media_id.clone();
		let conn = ctx.data::<CoreContext>()?.conn.as_ref();

		let sessions = media_annotation::Entity::find()
			.filter(media_annotation::Column::UserId.eq(user_id))
			.filter(media_annotation::Column::MediaId.eq(media_id))
			.all(conn)
			.await?;

		Ok(sessions)
	}

	async fn bookmarks(&self, ctx: &Context<'_>) -> Result<Vec<Bookmark>> {
		let AuthContext { user, .. } = ctx.data::<AuthContext>()?;
		let conn = ctx.data::<CoreContext>()?.conn.as_ref();
		if self.media_id.is_empty() {
			return Err("Media ID not set".into());
		}

		let id = self.media_id.clone();

		Ok(
			bookmark::Entity::find_for_user_and_media_id(user, id.as_ref())
				.into_model::<bookmark::Model>()
				.all(conn)
				.await?
				.into_iter()
				.map(Bookmark::from)
				.collect(),
		)
	}

	async fn media(&self, ctx: &Context<'_>) -> Result<Media> {
		let conn = ctx.data::<CoreContext>()?.conn.as_ref();

		let model = media::ModelWithMetadata::find_by_id(self.media_id.clone())
			.into_model::<media::ModelWithMetadata>()
			.one(conn)
			.await?
			.ok_or("Media not found")?;

		Ok(model.into())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use epub::doc::ResourceItem;
	use models::entity::media::MediaIdentSelect;

	#[tokio::test]
	async fn test_epub_try_from() {
		let mut epub_doc = EpubDoc::mock().unwrap();
		epub_doc.resources.insert(
			"test.css".to_string(),
			ResourceItem {
				path: PathBuf::from("test.css"),
				mime: "text/css".to_string(),
				properties: None,
			},
		);
		epub_doc.toc = vec![NavPoint {
			label: "test".to_string(),
			content: PathBuf::from("test.html"),
			children: vec![],
			play_order: Some(0),
		}];
		epub_doc.root_base = PathBuf::from("/");
		epub_doc.root_file = PathBuf::from("test.html");
		let epub = Epub::try_from_with_epub(
			MediaIdentSelect {
				id: "test".to_string(),
				path: "test.epub".to_string(),
			},
			epub_doc,
		)
		.unwrap();
		assert_eq!(epub.media_id, "test");
		assert_eq!(epub.resources.get("test.css").unwrap().0, "test.css");
		assert_eq!(epub.resources.get("test.css").unwrap().1, "text/css");
		assert_eq!(epub.toc.len(), 1);
		assert_eq!(epub.toc[0], "{\"label\":\"test\",\"content\":\"test.html\",\"children\":[],\"play_order\":0}".to_string());
		assert_eq!(epub.root_base, "/");
		assert_eq!(epub.root_file, "test.html");
	}

	// Test for malformed epub file, non-utf8 path are os dependent so only run on linux or mac
	// since windows uses utf-16 for paths
	#[cfg(any(target_os = "linux", target_os = "macos"))]
	#[tokio::test]
	async fn test_epub_try_from_malformed() {
		use std::ffi::OsString;
		use std::os::unix::ffi::OsStringExt;
		let malformed_path = PathBuf::from(OsString::from_vec(vec![255]));
		let mut epub_doc = EpubDoc::mock().unwrap();
		epub_doc.resources.insert(
			"test.css".to_string(),
			ResourceItem {
				mime: "text/css".to_string(),
				path: malformed_path.clone(),
				properties: None,
			},
		);
		let epub = Epub::try_from_with_epub(
			MediaIdentSelect {
				id: "test".to_string(),
				path: "test.epub".to_string(),
			},
			epub_doc,
		);
		assert!(epub.is_err());
		// try with toc
		epub_doc = EpubDoc::mock().unwrap();
		epub_doc.toc = vec![NavPoint {
			label: "test".to_string(),
			content: malformed_path.clone(),
			children: vec![],
			play_order: Some(0),
		}];
		let epub = Epub::try_from_with_epub(
			MediaIdentSelect {
				id: "test".to_string(),
				path: "test.epub".to_string(),
			},
			epub_doc,
		);
		assert!(epub.is_err());
		// try with base file
		epub_doc = EpubDoc::mock().unwrap();
		epub_doc.root_base = malformed_path.clone();
		let epub = Epub::try_from_with_epub(
			MediaIdentSelect {
				id: "test".to_string(),
				path: "test.epub".to_string(),
			},
			epub_doc,
		);
		assert!(epub.is_err());
	}

	#[test]
	fn test_try_from_fb2() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("book.fb2");
		std::fs::write(
			&path,
			r#"<?xml version="1.0" encoding="utf-8"?>
<FictionBook xmlns="http://www.gribuser.ru/xml/fictionbook/2.0">
  <description><title-info>
    <author><first-name>Test</first-name><last-name>Author</last-name></author>
    <book-title>GraphQL FB2</book-title>
    <lang>en</lang>
  </title-info></description>
  <body>
    <section id="s1"><title><p>One</p></title><p>Body text</p></section>
  </body>
</FictionBook>"#,
		)
		.unwrap();

		let epub = Epub::try_from(MediaIdentSelect {
			id: "fb2-media-1".to_string(),
			path: path.to_string_lossy().to_string(),
		})
		.expect("fb2 as Epub GraphQL object");

		assert_eq!(epub.media_id, "fb2-media-1");
		assert_eq!(epub.spine.len(), 1);
		assert_eq!(epub.toc.len(), 1);
		assert_eq!(
			epub.metadata.get("title"),
			Some(&vec!["GraphQL FB2".to_string()])
		);
	}
}
