use std::io::Write;

use models::entity::media;
use sea_orm::{ActiveModelTrait, ActiveValue, IntoActiveModel};
use serde_json::Value;
use tempfile::TempDir;
use tests::fake_data;

use crate::common::{TestApp, series::setup_single_series_with_n_books};

const SAMPLE_PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

fn sample_fb2_xml() -> String {
	format!(
		r##"<?xml version="1.0" encoding="utf-8"?>
<FictionBook xmlns="http://www.gribuser.ru/xml/fictionbook/2.0" xmlns:l="http://www.w3.org/1999/xlink">
  <description>
    <title-info>
      <author><first-name>Ada</first-name><last-name>Lovelace</last-name></author>
      <book-title>Analytical Engine Notes</book-title>
      <coverpage><image l:href="#cover.png"/></coverpage>
      <lang>en</lang>
    </title-info>
  </description>
  <body>
    <section id="ch1">
      <title><p>Chapter One</p></title>
      <p>The analytical engine weaves algebraic patterns.</p>
    </section>
  </body>
  <binary id="cover.png" content-type="image/png">{SAMPLE_PNG_BASE64}</binary>
</FictionBook>"##
	)
}

async fn setup_fb2_book(zipped: bool) -> (TestApp, String, TempDir) {
	let app = TestApp::new_with_default_user().await;
	let db = app.conn();

	let dir = tempfile::tempdir().expect("tempdir");
	let file_path = if zipped {
		let p = dir.path().join("engine.fb2.zip");
		let f = std::fs::File::create(&p).expect("create fb2.zip");
		let mut z = zip::ZipWriter::new(f);
		z.start_file("engine.fb2", zip::write::FileOptions::<()>::default())
			.expect("start entry");
		z.write_all(sample_fb2_xml().as_bytes()).expect("write xml");
		z.finish().expect("finish zip");
		p
	} else {
		let p = dir.path().join("engine.fb2");
		std::fs::write(&p, sample_fb2_xml()).expect("write fb2");
		p
	};

	let library = fake_data::Library {
		id: Some("fb2_lib".to_string()),
		name: Some("FB2 Library".to_string()),
		..Default::default()
	}
	.insert(db)
	.await;

	let (_, books) = setup_single_series_with_n_books(
		&app,
		fake_data::Series {
			id: Some("fb2_series".to_string()),
			name: Some("FB2 Series".to_string()),
			library_id: Some(library.id.clone()),
			..Default::default()
		},
		1,
	)
	.await;

	let book = books.into_iter().next().expect("expected one book");
	let mut active: media::ActiveModel = book.into_active_model();
	active.path = ActiveValue::Set(file_path.to_string_lossy().to_string());
	active.extension = ActiveValue::Set(if zipped {
		"fb2.zip".to_string()
	} else {
		"fb2".to_string()
	});
	let book = active.update(db).await.expect("update media");

	(app, book.id, dir)
}

fn resource_path_from_href(href: &str) -> &str {
	href.split_once("/api/v2/")
		.map(|(_, rest)| rest)
		.unwrap_or(href)
}

#[tokio::test]
async fn test_fb2_http_streaming_search_and_thumbnail() {
	for zipped in [false, true] {
		let (app, book_id, _dir) = setup_fb2_book(zipped).await;

		let manifest_resp = app
			.get(format!("/api/v2/epub/{book_id}/manifest.json").as_str())
			.await;
		manifest_resp.assert_status_ok();
		let manifest: Value = manifest_resp.json();

		let reading_order = manifest
			.get("readingOrder")
			.and_then(Value::as_array)
			.expect("readingOrder");
		assert_eq!(reading_order.len(), 2);

		let chapter_href = reading_order[1]
			.get("href")
			.and_then(Value::as_str)
			.expect("chapter href");
		let chapter_resp = app
			.get(&format!(
				"/api/v2/{}",
				resource_path_from_href(chapter_href)
			))
			.await;
		chapter_resp.assert_status_ok();
		let chapter_ct = chapter_resp
			.headers()
			.get("content-type")
			.and_then(|v| v.to_str().ok())
			.unwrap_or_default();
		assert!(chapter_ct.contains("application/xhtml+xml"));
		assert!(String::from_utf8_lossy(chapter_resp.as_bytes()).contains("algebraic"));

		let css_resp = app
			.get(format!("/api/v2/epub/{book_id}/resource/styles/fb2.css").as_str())
			.await;
		css_resp.assert_status_ok();
		let css_ct = css_resp
			.headers()
			.get("content-type")
			.and_then(|v| v.to_str().ok())
			.unwrap_or_default();
		assert!(css_ct.contains("text/css"));

		let missing_resp = app
			.get(format!("/api/v2/epub/{book_id}/resource/does-not-exist").as_str())
			.await;
		missing_resp.assert_status_not_found();

		let positions_resp = app
			.get(format!("/api/v2/epub/{book_id}/positions.json").as_str())
			.await;
		positions_resp.assert_status_ok();
		let positions: Value = positions_resp.json();
		assert!(positions.get("total").and_then(Value::as_u64).unwrap_or(0) >= 1);

		let search_resp = app
			.get(format!("/api/v2/epub/{book_id}/search?q=algebraic").as_str())
			.await;
		search_resp.assert_status_ok();
		let search_json: Value = search_resp.json();
		let results = search_json
			.get("results")
			.and_then(Value::as_array)
			.expect("results");
		assert_eq!(results.len(), 1);

		let cover_resp = app
			.get(format!("/api/v2/media/{book_id}/page/1").as_str())
			.await;
		cover_resp.assert_status_ok();
		let cover_ct = cover_resp
			.headers()
			.get("content-type")
			.and_then(|v| v.to_str().ok())
			.unwrap_or_default();
		assert!(cover_ct.contains("image/png"));
		assert!(!cover_resp.as_bytes().is_empty());
	}
}
