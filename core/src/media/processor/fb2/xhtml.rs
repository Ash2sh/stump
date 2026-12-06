use std::{
	collections::{BTreeMap, HashMap, HashSet},
	fmt::Write as _,
};

use quick_xml::escape::{escape, partial_escape};

use crate::fs_utils::ContentType;

use super::parser::{
	Fb2Block, Fb2Body, Fb2Inline, Fb2Metadata, Fb2Node, Fb2Section, Fb2Stanza, ParsedFb2,
	title_blocks_to_text,
};

pub const FB2_STYLESHEET_PATH: &str = "styles/fb2.css";
/// Approximate uncompressed XHTML bytes per ADE synthetic page, matching EPUB's
/// 1 KiB deflate-compressed page-density heuristic.
pub const FB2_UNCOMPRESSED_PAGE_BYTES: usize = 3072;

#[derive(Debug, Clone)]
pub struct Fb2Chapter {
	pub id: String,
	pub package_path: String,
	pub title: Option<String>,
	pub xhtml: String,
}

#[derive(Debug, Clone)]
pub struct Fb2TocEntry {
	pub label: String,
	pub href: String,
	pub children: Vec<Fb2TocEntry>,
}

#[derive(Debug, Clone)]
pub struct Fb2Resource {
	pub content_type: ContentType,
	pub data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct Fb2Publication {
	pub metadata: Fb2Metadata,
	pub chapters: Vec<Fb2Chapter>,
	pub toc: Vec<Fb2TocEntry>,
	pub resources: BTreeMap<String, Fb2Resource>,
	pub cover_resource_path: Option<String>,
	pub synthetic_pages: i32,
}

impl Fb2Publication {
	/// Estimate in-memory size of chapters and embedded binary resources in bytes.
	pub fn estimated_bytes(&self) -> usize {
		let chapter_bytes: usize = self
			.chapters
			.iter()
			.map(|ch| ch.id.len() + ch.package_path.len() + ch.xhtml.len())
			.sum();
		let resource_bytes: usize = self
			.resources
			.iter()
			.map(|(k, res)| k.len() + res.data.len())
			.sum();
		chapter_bytes + resource_bytes
	}
}

pub const FB2_BASE_CSS: &str = r#"
body { line-height: 1.6; margin: 0 auto; padding: 0 0.5em; }
h1, h2, h3, h4, h5, h6 { margin: 1.2em 0 0.6em; line-height: 1.25; text-align: center; }
p { margin: 0.45em 0; text-indent: 1.5em; }
p.fb2-empty-line { height: 1em; text-indent: 0; }
.fb2-subtitle { font-weight: 600; text-align: center; margin: 1em 0 0.5em; text-indent: 0; }
.fb2-epigraph { margin: 1em 0 1.25em 25%; font-style: italic; font-size: 0.95em; }
.fb2-epigraph p, .fb2-cite p { text-indent: 0; }
.fb2-cite { margin: 0.8em 1.5em; padding-left: 0.9em; border-left: 2px solid currentColor; opacity: 0.9; }
.fb2-text-author { text-align: right; font-style: italic; margin-top: 0.35em; text-indent: 0; }
.fb2-poem { margin: 1em auto; max-width: 90%; }
.fb2-stanza { margin: 0.7em 0; }
.fb2-verse { margin: 0.15em 0; text-indent: 0; padding-left: 1.5em; }
.fb2-poem-date { text-align: right; font-size: 0.9em; text-indent: 0; }
.fb2-image { text-align: center; margin: 1em 0; text-indent: 0; }
.fb2-image img, img.fb2-inline-image { max-width: 100%; height: auto; }
.fb2-cover { display: flex; justify-content: center; align-items: center; min-height: 92vh; text-align: center; }
.fb2-cover img { max-width: 100%; max-height: 92vh; height: auto; object-fit: contain; }
a.fb2-note-ref { vertical-align: super; font-size: 0.78em; text-decoration: none; }
table.fb2-table { width: 100%; border-collapse: collapse; margin: 1em 0; }
table.fb2-table th, table.fb2-table td { border: 1px solid currentColor; padding: 0.35em 0.5em; }
"#;

/// Convert a parsed FB2 AST into chapterized XHTML5 / EPUB 3 XHTML documents, TOC, and resources.
pub(crate) fn build_fb2_publication(parsed: ParsedFb2) -> Fb2Publication {
	let ParsedFb2 {
		metadata,
		mut bodies,
		binaries,
		has_image_binary,
	} = parsed;

	let first_binary_path = binaries.first().map(|bin| bin.safe_path.clone());
	let mut binary_path_by_id: HashMap<String, String> =
		HashMap::with_capacity(binaries.len());
	let mut resources = BTreeMap::new();
	for bin in binaries {
		binary_path_by_id.insert(bin.id.to_ascii_lowercase(), bin.safe_path.clone());
		resources.insert(
			bin.safe_path,
			Fb2Resource {
				content_type: bin.content_type,
				data: bin.data,
			},
		);
	}

	let cover_resource_path = metadata
		.cover_id
		.as_deref()
		.and_then(|id| binary_path_by_id.get(&id.to_ascii_lowercase()))
		.cloned()
		.or(first_binary_path);

	let mut existing_ids = HashSet::new();
	for body in &bodies {
		collect_existing_ids_in_body(body, &mut existing_ids);
	}
	let mut auto_id_seq = 1usize;
	for body in &mut bodies {
		for sec in &mut body.sections {
			assign_missing_nested_section_ids(
				sec,
				false,
				&mut auto_id_seq,
				&mut existing_ids,
			);
		}
	}

	let lang = metadata.language.as_deref().unwrap_or("und");

	// Split bodies into primary reading bodies vs secondary bodies (notes/comments).
	let (primary_bodies, secondary_bodies): (Vec<&Fb2Body>, Vec<&Fb2Body>) =
		bodies.iter().partition(|b| {
			!matches!(
				b.name.as_deref().map(str::to_ascii_lowercase).as_deref(),
				Some("notes") | Some("comments")
			)
		});

	let mut id_to_chapter: HashMap<String, String> = HashMap::new();
	let mut planned = Vec::new();
	let mut planned_toc = Vec::new();
	let mut chapter_seq = 1usize;
	let mut fallback_chapter_num = 1usize;

	for body in primary_bodies {
		let has_preamble = !body.title_blocks.is_empty()
			|| !body.epigraphs.is_empty()
			|| body.cover_image.is_some()
			|| !body.loose_blocks.is_empty()
			|| body.sections.is_empty();

		if has_preamble {
			let ch_path = format!("chapters/ch-{chapter_seq:04}.xhtml");
			chapter_seq += 1;
			collect_block_ids(&body.title_blocks, &ch_path, &mut id_to_chapter);
			collect_block_ids(&body.epigraphs, &ch_path, &mut id_to_chapter);
			collect_block_ids(&body.loose_blocks, &ch_path, &mut id_to_chapter);

			let title = title_blocks_to_text(&body.title_blocks)
				.or_else(|| metadata.title.clone());
			if let Some(ref label) = title {
				planned_toc.push(Fb2TocEntry {
					label: label.clone(),
					href: ch_path.clone(),
					children: Vec::new(),
				});
			}
			planned.push(PlannedChapter::BodyPreamble {
				id: format!("ch-{}", planned.len() + 1),
				package_path: ch_path,
				title,
				body,
			});
		}

		for section in &body.sections {
			planned_toc.extend(plan_primary_section(
				section,
				&mut chapter_seq,
				&mut fallback_chapter_num,
				&mut planned,
				&mut id_to_chapter,
			));
		}
	}

	for (idx, body) in secondary_bodies.into_iter().enumerate() {
		let suffix = if idx == 0
			&& body
				.name
				.as_deref()
				.is_some_and(|n| n.eq_ignore_ascii_case("notes"))
		{
			"notes".to_string()
		} else {
			format!("body-{}", idx + 1)
		};
		let ch_path = format!("chapters/{suffix}.xhtml");
		collect_block_ids(&body.title_blocks, &ch_path, &mut id_to_chapter);
		collect_block_ids(&body.epigraphs, &ch_path, &mut id_to_chapter);
		collect_block_ids(&body.loose_blocks, &ch_path, &mut id_to_chapter);
		for sec in &body.sections {
			collect_section_ids(sec, &ch_path, &mut id_to_chapter);
		}

		let default_label = match body.name.as_deref() {
			Some(name) if name.eq_ignore_ascii_case("notes") => "Notes".to_string(),
			Some(name) if name.eq_ignore_ascii_case("comments") => "Comments".to_string(),
			_ => "Appendix".to_string(),
		};
		let title = title_blocks_to_text(&body.title_blocks).unwrap_or(default_label);
		planned_toc.push(Fb2TocEntry {
			label: title.clone(),
			href: ch_path.clone(),
			children: Vec::new(),
		});
		planned.push(PlannedChapter::FullBody {
			id: suffix,
			package_path: ch_path,
			title,
			body,
		});
	}

	let mut chapters = Vec::with_capacity(planned.len() + 1);

	// Emit dedicated cover page chapter if cover image exists.
	if let Some(ref cover_path) = cover_resource_path {
		let mut cover_body = String::from(r#"<div class="fb2-cover"><img src="../"#);
		push_escaped_attr(cover_path, &mut cover_body);
		cover_body.push_str(r#"" alt="Cover"/></div>"#);
		let xhtml = wrap_xhtml(
			metadata.title.as_deref().unwrap_or("Cover"),
			lang,
			&cover_body,
		);
		chapters.push(Fb2Chapter {
			id: "cover".to_string(),
			package_path: "chapters/cover.xhtml".to_string(),
			title: Some("Cover".to_string()),
			xhtml,
		});
	}

	let ctx = RenderContext {
		binary_path_by_id: &binary_path_by_id,
		id_to_chapter: &id_to_chapter,
	};

	for item in planned {
		match item {
			PlannedChapter::BodyPreamble {
				id,
				package_path,
				title,
				body,
			} => {
				let mut html = String::new();
				render_title_blocks(
					&body.title_blocks,
					1,
					&ctx,
					&package_path,
					&mut html,
				);
				for epi in &body.epigraphs {
					render_block(epi, &ctx, &package_path, &mut html);
				}
				if let Some(ref img) = body.cover_image {
					render_block(img, &ctx, &package_path, &mut html);
				}
				for blk in &body.loose_blocks {
					render_block(blk, &ctx, &package_path, &mut html);
				}
				if html.trim().is_empty() {
					html.push_str("<p class=\"fb2-empty-line\"/>");
				}
				let xhtml =
					wrap_xhtml(title.as_deref().unwrap_or("Introduction"), lang, &html);
				chapters.push(Fb2Chapter {
					id,
					package_path,
					title,
					xhtml,
				});
			},
			PlannedChapter::SectionPreamble {
				id,
				package_path,
				title,
				section,
			} => {
				let mut html = String::from("<section");
				push_id_attr(section.id.as_deref(), &mut html);
				html.push('>');
				render_title_blocks(
					&section.title_blocks,
					1,
					&ctx,
					&package_path,
					&mut html,
				);
				for epi in &section.epigraphs {
					render_block(epi, &ctx, &package_path, &mut html);
				}
				if let Some(ref img) = section.cover_image {
					render_block(img, &ctx, &package_path, &mut html);
				}
				html.push_str("</section>");
				let xhtml = wrap_xhtml(&title, lang, &html);
				chapters.push(Fb2Chapter {
					id,
					package_path,
					title: Some(title),
					xhtml,
				});
			},
			PlannedChapter::Section {
				id,
				package_path,
				title,
				section,
			} => {
				let mut html = String::new();
				render_section(section, 1, &ctx, &package_path, &mut html);
				let xhtml = wrap_xhtml(&title, lang, &html);
				chapters.push(Fb2Chapter {
					id,
					package_path,
					title: Some(title),
					xhtml,
				});
			},
			PlannedChapter::FullBody {
				id,
				package_path,
				title,
				body,
			} => {
				let mut html = String::new();
				render_title_blocks(
					&body.title_blocks,
					1,
					&ctx,
					&package_path,
					&mut html,
				);
				for epi in &body.epigraphs {
					render_block(epi, &ctx, &package_path, &mut html);
				}
				if let Some(ref img) = body.cover_image {
					render_block(img, &ctx, &package_path, &mut html);
				}
				for blk in &body.loose_blocks {
					render_block(blk, &ctx, &package_path, &mut html);
				}
				for sec in &body.sections {
					render_section(sec, 2, &ctx, &package_path, &mut html);
				}
				let xhtml = wrap_xhtml(&title, lang, &html);
				chapters.push(Fb2Chapter {
					id,
					package_path,
					title: Some(title),
					xhtml,
				});
			},
		}
	}

	let has_unparsed_cover = cover_resource_path.is_none() && has_image_binary;
	if chapters.is_empty() && !has_unparsed_cover {
		let fallback_title = metadata.title.clone().unwrap_or_else(|| "Book".to_string());
		let xhtml = wrap_xhtml(&fallback_title, lang, "<p class=\"fb2-empty-line\"/>");
		chapters.push(Fb2Chapter {
			id: "ch-1".to_string(),
			package_path: "chapters/ch-0001.xhtml".to_string(),
			title: Some(fallback_title),
			xhtml,
		});
	}

	let cover_page_offset = i32::from(has_unparsed_cover);
	let synthetic_pages = (chapters
		.iter()
		.map(|ch| ch.xhtml.len().div_ceil(FB2_UNCOMPRESSED_PAGE_BYTES).max(1) as i32)
		.sum::<i32>()
		+ cover_page_offset)
		.max(1);

	Fb2Publication {
		metadata,
		chapters,
		toc: planned_toc,
		resources,
		cover_resource_path,
		synthetic_pages,
	}
}

enum PlannedChapter<'a> {
	BodyPreamble {
		id: String,
		package_path: String,
		title: Option<String>,
		body: &'a Fb2Body,
	},
	SectionPreamble {
		id: String,
		package_path: String,
		title: String,
		section: &'a Fb2Section,
	},
	Section {
		id: String,
		package_path: String,
		title: String,
		section: &'a Fb2Section,
	},
	FullBody {
		id: String,
		package_path: String,
		title: String,
		body: &'a Fb2Body,
	},
}

impl PlannedChapter<'_> {
	fn package_path(&self) -> &str {
		match self {
			Self::BodyPreamble { package_path, .. }
			| Self::SectionPreamble { package_path, .. }
			| Self::Section { package_path, .. }
			| Self::FullBody { package_path, .. } => package_path,
		}
	}
}

fn is_container_section(sec: &Fb2Section) -> bool {
	let mut child_sections = 0usize;
	for node in &sec.content {
		match node {
			Fb2Node::Block(_) => return false,
			Fb2Node::Section(_) => child_sections += 1,
		}
	}
	child_sections >= 2
}

fn plan_primary_section<'a>(
	section: &'a Fb2Section,
	chapter_seq: &mut usize,
	fallback_chapter_num: &mut usize,
	planned: &mut Vec<PlannedChapter<'a>>,
	id_to_chapter: &mut HashMap<String, String>,
) -> Vec<Fb2TocEntry> {
	if !is_container_section(section) {
		let ch_path = format!("chapters/ch-{:04}.xhtml", *chapter_seq);
		*chapter_seq += 1;
		collect_section_ids(section, &ch_path, id_to_chapter);

		let title = section.title_text.clone().unwrap_or_else(|| {
			let n = *fallback_chapter_num;
			*fallback_chapter_num += 1;
			format!("Chapter {n}")
		});
		let children = build_nested_toc(&section.content, &ch_path);
		planned.push(PlannedChapter::Section {
			id: format!("ch-{}", planned.len() + 1),
			package_path: ch_path.clone(),
			title: title.clone(),
			section,
		});
		return vec![Fb2TocEntry {
			label: title,
			href: ch_path,
			children,
		}];
	}

	let has_preamble = !section.epigraphs.is_empty() || section.cover_image.is_some();
	let mut preamble_path = None;

	if has_preamble {
		let ch_path = format!("chapters/ch-{:04}.xhtml", *chapter_seq);
		*chapter_seq += 1;
		if let Some(ref id) = section.id {
			id_to_chapter.insert(id.clone(), ch_path.clone());
		}
		collect_block_ids(&section.title_blocks, &ch_path, id_to_chapter);
		collect_block_ids(&section.epigraphs, &ch_path, id_to_chapter);

		let title = section.title_text.clone().unwrap_or_else(|| {
			let n = *fallback_chapter_num;
			*fallback_chapter_num += 1;
			format!("Chapter {n}")
		});
		planned.push(PlannedChapter::SectionPreamble {
			id: format!("ch-{}", planned.len() + 1),
			package_path: ch_path.clone(),
			title,
			section,
		});
		preamble_path = Some(ch_path);
	}

	let first_child_planned_idx = planned.len();
	let mut child_tocs = Vec::new();
	for node in &section.content {
		if let Fb2Node::Section(child) = node {
			child_tocs.extend(plan_primary_section(
				child,
				chapter_seq,
				fallback_chapter_num,
				planned,
				id_to_chapter,
			));
		}
	}

	let first_child_path = planned
		.get(first_child_planned_idx)
		.map(|ch| ch.package_path().to_string());

	if !has_preamble {
		if let Some(ref target_path) = first_child_path {
			if let Some(ref id) = section.id {
				id_to_chapter.insert(id.clone(), target_path.clone());
			}
			collect_block_ids(&section.title_blocks, target_path, id_to_chapter);
		}
	}

	let container_href = preamble_path.or(first_child_path);
	if let (Some(label), Some(href)) = (section.title_text.clone(), container_href) {
		vec![Fb2TocEntry {
			label,
			href,
			children: child_tocs,
		}]
	} else {
		child_tocs
	}
}

struct RenderContext<'a> {
	binary_path_by_id: &'a HashMap<String, String>,
	id_to_chapter: &'a HashMap<String, String>,
}

fn collect_existing_ids_in_body(body: &Fb2Body, ids: &mut HashSet<String>) {
	collect_block_ids_set(&body.title_blocks, ids);
	collect_block_ids_set(&body.epigraphs, ids);
	collect_block_ids_set(&body.loose_blocks, ids);
	for sec in &body.sections {
		collect_section_ids_set(sec, ids);
	}
}

fn collect_section_ids_set(sec: &Fb2Section, ids: &mut HashSet<String>) {
	if let Some(ref id) = sec.id {
		ids.insert(id.clone());
	}
	collect_block_ids_set(&sec.title_blocks, ids);
	collect_block_ids_set(&sec.epigraphs, ids);
	for node in &sec.content {
		match node {
			Fb2Node::Block(b) => collect_single_block_id_set(b, ids),
			Fb2Node::Section(sub) => collect_section_ids_set(sub, ids),
		}
	}
}

fn collect_block_ids_set(blocks: &[Fb2Block], ids: &mut HashSet<String>) {
	for b in blocks {
		collect_single_block_id_set(b, ids);
	}
}

fn collect_single_block_id_set(block: &Fb2Block, ids: &mut HashSet<String>) {
	match block {
		Fb2Block::Paragraph { id, .. }
		| Fb2Block::Subtitle { id, .. }
		| Fb2Block::Table { id, .. } => {
			if let Some(id) = id {
				ids.insert(id.clone());
			}
		},
		Fb2Block::Cite { id, blocks, .. } | Fb2Block::Epigraph { id, blocks, .. } => {
			if let Some(id) = id {
				ids.insert(id.clone());
			}
			collect_block_ids_set(blocks, ids);
		},
		Fb2Block::Poem {
			id,
			title,
			epigraphs,
			..
		} => {
			if let Some(id) = id {
				ids.insert(id.clone());
			}
			collect_block_ids_set(title, ids);
			collect_block_ids_set(epigraphs, ids);
		},
		Fb2Block::EmptyLine | Fb2Block::Image { .. } => {},
	}
}

fn assign_missing_nested_section_ids(
	sec: &mut Fb2Section,
	is_nested: bool,
	seq: &mut usize,
	existing_ids: &mut HashSet<String>,
) {
	if is_nested && sec.title_text.is_some() && sec.id.is_none() {
		loop {
			let candidate = format!("fb2-sec-{}", *seq);
			*seq += 1;
			if existing_ids.insert(candidate.clone()) {
				sec.id = Some(candidate);
				break;
			}
		}
	}
	for node in &mut sec.content {
		if let Fb2Node::Section(sub) = node {
			assign_missing_nested_section_ids(sub, true, seq, existing_ids);
		}
	}
}

fn collect_section_ids(
	sec: &Fb2Section,
	chapter_path: &str,
	map: &mut HashMap<String, String>,
) {
	if let Some(ref id) = sec.id {
		map.insert(id.clone(), chapter_path.to_string());
	}
	collect_block_ids(&sec.title_blocks, chapter_path, map);
	collect_block_ids(&sec.epigraphs, chapter_path, map);
	for node in &sec.content {
		match node {
			Fb2Node::Block(b) => collect_single_block_id(b, chapter_path, map),
			Fb2Node::Section(sub) => collect_section_ids(sub, chapter_path, map),
		}
	}
}

fn collect_block_ids(
	blocks: &[Fb2Block],
	chapter_path: &str,
	map: &mut HashMap<String, String>,
) {
	for b in blocks {
		collect_single_block_id(b, chapter_path, map);
	}
}

fn collect_single_block_id(
	block: &Fb2Block,
	chapter_path: &str,
	map: &mut HashMap<String, String>,
) {
	match block {
		Fb2Block::Paragraph { id, .. }
		| Fb2Block::Subtitle { id, .. }
		| Fb2Block::Table { id, .. } => {
			if let Some(id) = id {
				map.insert(id.clone(), chapter_path.to_string());
			}
		},
		Fb2Block::Cite { id, blocks, .. } | Fb2Block::Epigraph { id, blocks, .. } => {
			if let Some(id) = id {
				map.insert(id.clone(), chapter_path.to_string());
			}
			collect_block_ids(blocks, chapter_path, map);
		},
		Fb2Block::Poem {
			id,
			title,
			epigraphs,
			..
		} => {
			if let Some(id) = id {
				map.insert(id.clone(), chapter_path.to_string());
			}
			collect_block_ids(title, chapter_path, map);
			collect_block_ids(epigraphs, chapter_path, map);
		},
		Fb2Block::EmptyLine | Fb2Block::Image { .. } => {},
	}
}

fn build_nested_toc(nodes: &[Fb2Node], chapter_path: &str) -> Vec<Fb2TocEntry> {
	nodes
		.iter()
		.filter_map(|node| match node {
			Fb2Node::Section(sec) => build_section_toc(sec, chapter_path),
			Fb2Node::Block(_) => None,
		})
		.collect()
}

fn build_section_toc(sec: &Fb2Section, chapter_path: &str) -> Option<Fb2TocEntry> {
	let label = sec.title_text.clone()?;
	let href = match &sec.id {
		Some(id) => format!("{chapter_path}#{id}"),
		None => chapter_path.to_string(),
	};
	let children = build_nested_toc(&sec.content, chapter_path);
	Some(Fb2TocEntry {
		label,
		href,
		children,
	})
}

fn render_section(
	sec: &Fb2Section,
	heading_level: u8,
	ctx: &RenderContext<'_>,
	current_chapter: &str,
	out: &mut String,
) {
	out.push_str("<section");
	push_id_attr(sec.id.as_deref(), out);
	out.push('>');

	render_title_blocks(&sec.title_blocks, heading_level, ctx, current_chapter, out);
	for epi in &sec.epigraphs {
		render_block(epi, ctx, current_chapter, out);
	}
	if let Some(ref img) = sec.cover_image {
		render_block(img, ctx, current_chapter, out);
	}

	let next_level = (heading_level + 1).min(6);
	for node in &sec.content {
		match node {
			Fb2Node::Block(b) => render_block(b, ctx, current_chapter, out),
			Fb2Node::Section(sub) => {
				render_section(sub, next_level, ctx, current_chapter, out)
			},
		}
	}

	out.push_str("</section>");
}

fn render_title_blocks(
	blocks: &[Fb2Block],
	heading_level: u8,
	ctx: &RenderContext<'_>,
	current_chapter: &str,
	out: &mut String,
) {
	if blocks.is_empty() {
		return;
	}
	let level = heading_level.clamp(1, 6);
	out.push_str("<header class=\"fb2-title\">");
	for block in blocks {
		match block {
			Fb2Block::Paragraph { id, inlines } | Fb2Block::Subtitle { id, inlines } => {
				let _ = write!(out, "<h{level}");
				push_id_attr(id.as_deref(), out);
				out.push('>');
				render_inlines(inlines, ctx, current_chapter, out);
				let _ = write!(out, "</h{level}>");
			},
			other => render_block(other, ctx, current_chapter, out),
		}
	}
	out.push_str("</header>");
}

fn render_block(
	block: &Fb2Block,
	ctx: &RenderContext<'_>,
	current_chapter: &str,
	out: &mut String,
) {
	match block {
		Fb2Block::Paragraph { id, inlines } => {
			out.push_str("<p");
			push_id_attr(id.as_deref(), out);
			out.push('>');
			render_inlines(inlines, ctx, current_chapter, out);
			out.push_str("</p>");
		},
		Fb2Block::Subtitle { id, inlines } => {
			out.push_str("<p class=\"fb2-subtitle\"");
			push_id_attr(id.as_deref(), out);
			out.push('>');
			render_inlines(inlines, ctx, current_chapter, out);
			out.push_str("</p>");
		},
		Fb2Block::EmptyLine => {
			out.push_str("<p class=\"fb2-empty-line\"><br/></p>");
		},
		Fb2Block::Image {
			target_id,
			alt,
			title,
		} => {
			if let Some(safe_path) =
				ctx.binary_path_by_id.get(&target_id.to_ascii_lowercase())
			{
				out.push_str("<figure class=\"fb2-image\"><img src=\"../");
				push_escaped_attr(safe_path, out);
				out.push_str("\" alt=\"");
				push_escaped_attr(alt.as_deref().unwrap_or(""), out);
				out.push('"');
				if let Some(t) = title {
					out.push_str(" title=\"");
					push_escaped_attr(t, out);
					out.push('"');
				}
				out.push_str("/></figure>");
			}
		},
		Fb2Block::Epigraph {
			id,
			blocks,
			text_authors,
		} => {
			out.push_str("<blockquote class=\"fb2-epigraph\"");
			push_id_attr(id.as_deref(), out);
			out.push('>');
			for b in blocks {
				render_block(b, ctx, current_chapter, out);
			}
			for author in text_authors {
				out.push_str("<p class=\"fb2-text-author\">");
				render_inlines(author, ctx, current_chapter, out);
				out.push_str("</p>");
			}
			out.push_str("</blockquote>");
		},
		Fb2Block::Cite {
			id,
			blocks,
			text_authors,
		} => {
			out.push_str("<blockquote class=\"fb2-cite\"");
			push_id_attr(id.as_deref(), out);
			out.push('>');
			for b in blocks {
				render_block(b, ctx, current_chapter, out);
			}
			for author in text_authors {
				out.push_str("<p class=\"fb2-text-author\">");
				render_inlines(author, ctx, current_chapter, out);
				out.push_str("</p>");
			}
			out.push_str("</blockquote>");
		},
		Fb2Block::Poem {
			id,
			title,
			epigraphs,
			stanzas,
			text_authors,
			date,
		} => {
			out.push_str("<div class=\"fb2-poem\"");
			push_id_attr(id.as_deref(), out);
			out.push('>');
			render_title_blocks(title, 3, ctx, current_chapter, out);
			for epi in epigraphs {
				render_block(epi, ctx, current_chapter, out);
			}
			for stanza in stanzas {
				render_stanza(stanza, ctx, current_chapter, out);
			}
			for author in text_authors {
				out.push_str("<p class=\"fb2-text-author\">");
				render_inlines(author, ctx, current_chapter, out);
				out.push_str("</p>");
			}
			if let Some(d) = date {
				out.push_str("<p class=\"fb2-poem-date\">");
				push_escaped_text(d, out);
				out.push_str("</p>");
			}
			out.push_str("</div>");
		},
		Fb2Block::Table { id, rows } => {
			out.push_str("<table class=\"fb2-table\"");
			push_id_attr(id.as_deref(), out);
			out.push('>');
			for row in rows {
				out.push_str("<tr>");
				for cell in row {
					let tag = if cell.is_header { "th" } else { "td" };
					out.push('<');
					out.push_str(tag);
					if let Some(n) = cell
						.colspan
						.as_deref()
						.and_then(|s| s.trim().parse::<u32>().ok())
						.filter(|&n| n > 0)
					{
						let _ = write!(out, " colspan=\"{n}\"");
					}
					if let Some(n) = cell
						.rowspan
						.as_deref()
						.and_then(|s| s.trim().parse::<u32>().ok())
						.filter(|&n| n > 0)
					{
						let _ = write!(out, " rowspan=\"{n}\"");
					}
					if let Some(safe_align) =
						cell.align.as_deref().and_then(sanitize_text_align)
					{
						out.push_str(" style=\"text-align:");
						out.push_str(safe_align);
						out.push('"');
					}
					out.push('>');
					render_inlines(&cell.inlines, ctx, current_chapter, out);
					out.push_str("</");
					out.push_str(tag);
					out.push('>');
				}
				out.push_str("</tr>");
			}
			out.push_str("</table>");
		},
	}
}

fn sanitize_text_align(raw: &str) -> Option<&'static str> {
	match raw.trim().to_ascii_lowercase().as_str() {
		"left" => Some("left"),
		"right" => Some("right"),
		"center" => Some("center"),
		"justify" => Some("justify"),
		_ => None,
	}
}

fn render_stanza(
	stanza: &Fb2Stanza,
	ctx: &RenderContext<'_>,
	current_chapter: &str,
	out: &mut String,
) {
	out.push_str("<div class=\"fb2-stanza\">");
	render_title_blocks(&stanza.title, 4, ctx, current_chapter, out);
	if let Some(ref sub) = stanza.subtitle {
		out.push_str("<p class=\"fb2-subtitle\">");
		render_inlines(sub, ctx, current_chapter, out);
		out.push_str("</p>");
	}
	for line in &stanza.lines {
		out.push_str("<p class=\"fb2-verse\">");
		render_inlines(line, ctx, current_chapter, out);
		out.push_str("</p>");
	}
	out.push_str("</div>");
}

fn render_inlines(
	inlines: &[Fb2Inline],
	ctx: &RenderContext<'_>,
	current_chapter: &str,
	out: &mut String,
) {
	for item in inlines {
		match item {
			Fb2Inline::Text(text) => push_escaped_text(text, out),
			Fb2Inline::Emphasis(c) => {
				out.push_str("<em>");
				render_inlines(c, ctx, current_chapter, out);
				out.push_str("</em>");
			},
			Fb2Inline::Strong(c) => {
				out.push_str("<strong>");
				render_inlines(c, ctx, current_chapter, out);
				out.push_str("</strong>");
			},
			Fb2Inline::Strikethrough(c) => {
				out.push_str("<del>");
				render_inlines(c, ctx, current_chapter, out);
				out.push_str("</del>");
			},
			Fb2Inline::Sub(c) => {
				out.push_str("<sub>");
				render_inlines(c, ctx, current_chapter, out);
				out.push_str("</sub>");
			},
			Fb2Inline::Sup(c) => {
				out.push_str("<sup>");
				render_inlines(c, ctx, current_chapter, out);
				out.push_str("</sup>");
			},
			Fb2Inline::Code(c) => {
				out.push_str("<code>");
				render_inlines(c, ctx, current_chapter, out);
				out.push_str("</code>");
			},
			Fb2Inline::Link {
				href,
				link_type,
				children,
			} => {
				if let Some(resolved) =
					sanitize_and_resolve_href(href, ctx.id_to_chapter, current_chapter)
				{
					out.push_str("<a");
					if link_type.as_deref() == Some("note") {
						out.push_str(" class=\"fb2-note-ref\"");
					}
					out.push_str(" href=\"");
					push_escaped_attr(&resolved, out);
					out.push_str("\">");
					render_inlines(children, ctx, current_chapter, out);
					out.push_str("</a>");
				} else {
					render_inlines(children, ctx, current_chapter, out);
				}
			},
			Fb2Inline::Image {
				target_id,
				alt,
				title,
			} => {
				if let Some(safe_path) =
					ctx.binary_path_by_id.get(&target_id.to_ascii_lowercase())
				{
					out.push_str("<img class=\"fb2-inline-image\" src=\"../");
					push_escaped_attr(safe_path, out);
					out.push_str("\" alt=\"");
					push_escaped_attr(alt.as_deref().unwrap_or(""), out);
					out.push('"');
					if let Some(t) = title {
						out.push_str(" title=\"");
						push_escaped_attr(t, out);
						out.push('"');
					}
					out.push_str("/>");
				}
			},
		}
	}
}

fn sanitize_and_resolve_href(
	href: &str,
	id_to_chapter: &HashMap<String, String>,
	current_chapter: &str,
) -> Option<String> {
	let trimmed = href.trim();
	if trimmed.is_empty() || trimmed.bytes().any(|b| b < 0x20 || b == 0x7F) {
		return None;
	}

	if let Some(target_id) = trimmed.strip_prefix('#') {
		if target_id.is_empty() {
			return None;
		}
		if let Some(target_chapter) = id_to_chapter.get(target_id) {
			if target_chapter == current_chapter {
				return Some(format!("#{target_id}"));
			}
			let filename = target_chapter
				.strip_prefix("chapters/")
				.unwrap_or(target_chapter);
			return Some(format!("{filename}#{target_id}"));
		}
		return Some(format!("#{target_id}"));
	}

	let b = trimmed.as_bytes();
	let is_allowed_scheme = b
		.get(..7)
		.is_some_and(|p| p.eq_ignore_ascii_case(b"http://"))
		|| b.get(..8)
			.is_some_and(|p| p.eq_ignore_ascii_case(b"https://"))
		|| b.get(..7)
			.is_some_and(|p| p.eq_ignore_ascii_case(b"mailto:"));

	is_allowed_scheme.then(|| trimmed.to_string())
}

fn push_id_attr(id: Option<&str>, out: &mut String) {
	if let Some(id) = id {
		out.push_str(" id=\"");
		push_escaped_attr(id, out);
		out.push('"');
	}
}

fn wrap_xhtml(title: &str, lang: &str, body_html: &str) -> String {
	format!(
		"<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
<!DOCTYPE html>\n\
<html xmlns=\"http://www.w3.org/1999/xhtml\" xml:lang=\"{lang}\">\n\
<head>\n\
<meta charset=\"utf-8\"/>\n\
<title>{title}</title>\n\
<link rel=\"stylesheet\" type=\"text/css\" href=\"../{FB2_STYLESHEET_PATH}\"/>\n\
</head>\n\
<body>\n\
{body_html}\n\
</body>\n\
</html>",
		lang = escape(lang),
		title = partial_escape(title),
	)
}

#[inline]
fn push_escaped_text(s: &str, out: &mut String) {
	out.push_str(&partial_escape(s));
}

#[inline]
fn push_escaped_attr(s: &str, out: &mut String) {
	out.push_str(&escape(s));
}
