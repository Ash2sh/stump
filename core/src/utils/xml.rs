use std::borrow::Cow;

use quick_xml::escape::resolve_predefined_entity;

/// Returns the local name slice of a raw XML `QName` after any `prefix:`.
#[inline]
pub(crate) fn local_name_bytes(raw: &[u8]) -> &[u8] {
	raw.rsplit(|b| *b == b':').next().unwrap_or(raw)
}

/// Returns the ASCII-lowercased local name of a raw XML `QName`.
pub(crate) fn local_name_ascii_lower(raw: &[u8]) -> String {
	String::from_utf8_lossy(local_name_bytes(raw)).to_ascii_lowercase()
}

/// Resolve predefined XML/HTML5 named entities and numeric character references (`&#...;`, `&#x...;`).
pub(crate) fn resolve_xml_entity(name: &str) -> Option<Cow<'static, str>> {
	if let Some(predefined) = resolve_predefined_entity(name) {
		return Some(Cow::Borrowed(predefined));
	}

	let num = name.strip_prefix('#')?;
	let code = if let Some(hex) = num.strip_prefix(['x', 'X']) {
		u32::from_str_radix(hex, 16).ok()?
	} else {
		num.parse().ok()?
	};
	if code == 0 {
		return None;
	}
	char::from_u32(code).map(|c| Cow::Owned(c.to_string()))
}

/// Collapse runs of whitespace into single ASCII spaces and trim ends in-place.
pub(crate) fn normalize_whitespace(input: &str, collapse_nbsp: bool) -> String {
	let mut out = String::with_capacity(input.len());
	let mut last_was_space = true;
	for ch in input.chars() {
		if ch.is_whitespace() || (collapse_nbsp && ch == '\u{00A0}') {
			if !last_was_space {
				out.push(' ');
				last_was_space = true;
			}
		} else {
			out.push(ch);
			last_was_space = false;
		}
	}
	if out.ends_with(' ') {
		out.pop();
	}
	out
}
