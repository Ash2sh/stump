use std::collections::HashMap;

use crate::fs_utils::ContentType;

use super::parser::{
	Fb2Binary, Fb2Block, Fb2Body, Fb2Inline, Fb2Metadata, Fb2Node, Fb2Section, Fb2Stanza,
	ParsedFb2, title_blocks_to_text,
};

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
	pub package_path: String,
	pub content_type: ContentType,
	pub mime: String,
	pub data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct Fb2Publication {
	pub metadata: Fb2Metadata,
	pub chapters: Vec<Fb2Chapter>,
	pub toc: Vec<Fb2TocEntry>,
	pub resources: HashMap<String, Fb2Resource>,
	pub cover_resource_path: Option<String>,
	pub synthetic_pages: i32,
}

const FB2_BASE_CSS: &str = r#"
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

/// Convert a parsed FB2 AST into chapterized valid XHTML 1.1 documents, TOC, and resources.
pub(crate) fn build_fb2_publication(parsed: ParsedFb2) -> Fb2Publication {
	let binary_by_id: HashMap<String, &Fb2Binary> =
		parsed.binaries.iter().map(|b| (b.id.clone(), b)).collect();

	let cover_resource_path = parsed
		.metadata
		.cover_id
		.as_deref()
		.and_then(|id| binary_by_id.get(id))
		.map(|bin| bin.safe_path.clone())
		.or_else(|| parsed.binaries.first().map(|bin| bin.safe_path.clone()));

	let mut resources = HashMap::with_capacity(parsed.binaries.len());
	for bin in &parsed.binaries {
		resources.insert(
			bin.safe_path.clone(),
			Fb2Resource {
				package_path: bin.safe_path.clone(),
				content_type: bin.content_type,
				mime: bin.mime.clone(),
				data: bin.data.clone(),
			},
		);
	}

	let lang = parsed.metadata.language.as_deref().unwrap_or("und");

	// Split bodies into primary reading bodies vs secondary bodies (notes/comments).
	let (primary_bodies, secondary_bodies): (Vec<&Fb2Body>, Vec<&Fb2Body>) =
		parsed.bodies.iter().partition(|b| {
			!matches!(
				b.name.as_deref().map(str::to_ascii_lowercase).as_deref(),
				Some("notes") | Some("comments")
			)
		});

	// Precompute planned chapter paths and ID -> chapter_path map for cross-chapter links.
	let mut id_to_chapter: HashMap<String, String> = HashMap::new();
	let mut planned = Vec::new();
	let mut chapter_seq = 1usize;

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
			planned.push(PlannedChapter::BodyPreamble {
				id: format!("ch-{}", planned.len() + 1),
				package_path: ch_path,
				body,
			});
		}

		for section in &body.sections {
			let ch_path = format!("chapters/ch-{chapter_seq:04}.xhtml");
			chapter_seq += 1;
			collect_section_ids(section, &ch_path, &mut id_to_chapter);
			planned.push(PlannedChapter::Section {
				id: format!("ch-{}", planned.len() + 1),
				package_path: ch_path,
				section,
			});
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
		planned.push(PlannedChapter::FullBody {
			id: suffix,
			package_path: ch_path,
			body,
		});
	}

	let mut chapters = Vec::new();
	let mut toc = Vec::new();

	// Emit dedicated cover page chapter if cover image exists.
	if let Some(ref cover_path) = cover_resource_path {
		let cover_body = format!(
			r#"<div class="fb2-cover"><img src="../{}" alt="Cover"/></div>"#,
			escape_attr(cover_path)
		);
		let xhtml = wrap_xhtml(
			parsed.metadata.title.as_deref().unwrap_or("Cover"),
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

	let mut ctx = RenderContext {
		binary_by_id: &binary_by_id,
		id_to_chapter: &id_to_chapter,
	};

	let mut fallback_chapter_num = 1usize;
	for item in planned {
		match item {
			PlannedChapter::BodyPreamble {
				id,
				package_path,
				body,
			} => {
				let title = title_blocks_to_text(&body.title_blocks)
					.or_else(|| parsed.metadata.title.clone());
				let mut html = String::new();
				if let Some(ref img) = body.cover_image {
					render_block(img, &ctx, &package_path, &mut html);
				}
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
				for blk in &body.loose_blocks {
					render_block(blk, &ctx, &package_path, &mut html);
				}
				if html.trim().is_empty() {
					html.push_str("<p class=\"fb2-empty-line\"/>");
				}
				let xhtml =
					wrap_xhtml(title.as_deref().unwrap_or("Introduction"), lang, &html);
				if let Some(ref label) = title {
					toc.push(Fb2TocEntry {
						label: label.clone(),
						href: package_path.clone(),
						children: Vec::new(),
					});
				}
				chapters.push(Fb2Chapter {
					id,
					package_path,
					title,
					xhtml,
				});
			},
			PlannedChapter::Section {
				id,
				package_path,
				section,
			} => {
				let title = section
					.title_text
					.clone()
					.unwrap_or_else(|| format!("Chapter {fallback_chapter_num}"));
				fallback_chapter_num += 1;

				let mut html = String::new();
				render_section(section, 1, &mut ctx, &package_path, &mut html);
				let xhtml = wrap_xhtml(&title, lang, &html);

				let children = build_nested_toc(&section.content, &package_path);
				toc.push(Fb2TocEntry {
					label: title.clone(),
					href: package_path.clone(),
					children,
				});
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
				body,
			} => {
				let default_label = match body.name.as_deref() {
					Some(name) if name.eq_ignore_ascii_case("notes") => {
						"Notes".to_string()
					},
					Some(name) if name.eq_ignore_ascii_case("comments") => {
						"Comments".to_string()
					},
					_ => "Appendix".to_string(),
				};
				let title =
					title_blocks_to_text(&body.title_blocks).unwrap_or(default_label);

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
				for blk in &body.loose_blocks {
					render_block(blk, &ctx, &package_path, &mut html);
				}
				let mut children = Vec::new();
				for sec in &body.sections {
					render_section(sec, 2, &mut ctx, &package_path, &mut html);
					if let Some(entry) = build_section_toc(sec, &package_path) {
						children.push(entry);
					}
				}
				let xhtml = wrap_xhtml(&title, lang, &html);
				toc.push(Fb2TocEntry {
					label: title.clone(),
					href: package_path.clone(),
					children,
				});
				chapters.push(Fb2Chapter {
					id,
					package_path,
					title: Some(title),
					xhtml,
				});
			},
		}
	}

	if chapters.is_empty() {
		let fallback_title = parsed
			.metadata
			.title
			.clone()
			.unwrap_or_else(|| "Book".to_string());
		let xhtml = wrap_xhtml(&fallback_title, lang, "<p class=\"fb2-empty-line\"/>");
		chapters.push(Fb2Chapter {
			id: "ch-1".to_string(),
			package_path: "chapters/ch-0001.xhtml".to_string(),
			title: Some(fallback_title),
			xhtml,
		});
	}

	let synthetic_pages = chapters
		.iter()
		.map(|ch| ((ch.xhtml.len() as f64) / 1024.0).ceil().max(1.0) as i32)
		.sum::<i32>()
		.max(1);

	Fb2Publication {
		metadata: parsed.metadata,
		chapters,
		toc,
		resources,
		cover_resource_path,
		synthetic_pages,
	}
}

enum PlannedChapter<'a> {
	BodyPreamble {
		id: String,
		package_path: String,
		body: &'a Fb2Body,
	},
	Section {
		id: String,
		package_path: String,
		section: &'a Fb2Section,
	},
	FullBody {
		id: String,
		package_path: String,
		body: &'a Fb2Body,
	},
}

struct RenderContext<'a> {
	binary_by_id: &'a HashMap<String, &'a Fb2Binary>,
	id_to_chapter: &'a HashMap<String, String>,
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
	ctx: &mut RenderContext<'_>,
	current_chapter: &str,
	out: &mut String,
) {
	out.push_str("<section");
	if let Some(ref id) = sec.id {
		out.push_str(" id=\"");
		out.push_str(&escape_attr(id));
		out.push('"');
	}
	out.push('>');

	render_title_blocks(&sec.title_blocks, heading_level, ctx, current_chapter, out);
	if let Some(ref img) = sec.cover_image {
		render_block(img, ctx, current_chapter, out);
	}
	for epi in &sec.epigraphs {
		render_block(epi, ctx, current_chapter, out);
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
				out.push_str(&format!("<h{level}"));
				if let Some(id) = id {
					out.push_str(" id=\"");
					out.push_str(&escape_attr(id));
					out.push('"');
				}
				out.push('>');
				render_inlines(inlines, ctx, current_chapter, out);
				out.push_str(&format!("</h{level}>"));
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
			if let Some(bin) = ctx.binary_by_id.get(target_id) {
				out.push_str("<figure class=\"fb2-image\"><img src=\"../");
				out.push_str(&escape_attr(&bin.safe_path));
				out.push_str("\" alt=\"");
				out.push_str(&escape_attr(alt.as_deref().unwrap_or("")));
				out.push('"');
				if let Some(t) = title {
					out.push_str(" title=\"");
					out.push_str(&escape_attr(t));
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
				out.push_str(&escape_text(d));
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
					if let Some(ref cs) = cell.colspan {
						out.push_str(" colspan=\"");
						out.push_str(&escape_attr(cs));
						out.push('"');
					}
					if let Some(ref rs) = cell.rowspan {
						out.push_str(" rowspan=\"");
						out.push_str(&escape_attr(rs));
						out.push('"');
					}
					if let Some(ref align) = cell.align {
						out.push_str(" style=\"text-align:");
						out.push_str(&escape_attr(align));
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
			Fb2Inline::Text(text) => out.push_str(&escape_text(text)),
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
				let resolved = resolve_href(href, ctx.id_to_chapter, current_chapter);
				out.push_str("<a");
				if link_type.as_deref() == Some("note") {
					out.push_str(" class=\"fb2-note-ref\"");
				}
				out.push_str(" href=\"");
				out.push_str(&escape_attr(&resolved));
				out.push_str("\">");
				render_inlines(children, ctx, current_chapter, out);
				out.push_str("</a>");
			},
			Fb2Inline::Image {
				target_id,
				alt,
				title,
			} => {
				if let Some(bin) = ctx.binary_by_id.get(target_id) {
					out.push_str("<img class=\"fb2-inline-image\" src=\"../");
					out.push_str(&escape_attr(&bin.safe_path));
					out.push_str("\" alt=\"");
					out.push_str(&escape_attr(alt.as_deref().unwrap_or("")));
					out.push('"');
					if let Some(t) = title {
						out.push_str(" title=\"");
						out.push_str(&escape_attr(t));
						out.push('"');
					}
					out.push_str("/>");
				}
			},
		}
	}
}

fn resolve_href(
	href: &str,
	id_to_chapter: &HashMap<String, String>,
	current_chapter: &str,
) -> String {
	let trimmed = href.trim();
	if let Some(target_id) = trimmed.strip_prefix('#') {
		if let Some(target_chapter) = id_to_chapter.get(target_id) {
			if target_chapter == current_chapter {
				return format!("#{target_id}");
			}
			let filename = target_chapter
				.strip_prefix("chapters/")
				.unwrap_or(target_chapter);
			return format!("{filename}#{target_id}");
		}
	}
	trimmed.to_string()
}

fn push_id_attr(id: Option<&str>, out: &mut String) {
	if let Some(id) = id {
		out.push_str(" id=\"");
		out.push_str(&escape_attr(id));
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
<style type=\"text/css\">{FB2_BASE_CSS}</style>\n\
</head>\n\
<body>\n\
{body_html}\n\
</body>\n\
</html>",
		lang = escape_attr(lang),
		title = escape_text(title),
	)
}

fn escape_text(s: &str) -> String {
	let mut out = String::with_capacity(s.len());
	for ch in s.chars() {
		match ch {
			'&' => out.push_str("&amp;"),
			'<' => out.push_str("&lt;"),
			'>' => out.push_str("&gt;"),
			_ => out.push(ch),
		}
	}
	out
}

fn escape_attr(s: &str) -> String {
	let mut out = String::with_capacity(s.len());
	for ch in s.chars() {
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
