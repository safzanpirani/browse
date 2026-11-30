//! Parse only explicitly selected numeric Mendel flags from the document's unique TSDtV JSON string. Keep the
//! document and other flag values on the relay; only the selected typed fields cross into execute.

use std::ops::Range;

use anyhow::{Context, ensure};
use serde_json::{Map, Value};

pub(super) struct Mendel {
    source: String,
    span: Range<usize>,
    data: Value,
    keys: Vec<String>,
}

impl Mendel {
    pub fn keys(value: &Value) -> anyhow::Result<Vec<String>> {
        let keys = value.as_array().context("mendelFlags must be a list of numeric flag IDs")?;
        ensure!((1..=10).contains(&keys.len()), "mendelFlags accepts 1–10 IDs");
        keys.iter().map(|key| {
            let key = key.as_str().context("Mendel IDs must be strings")?;
            ensure!((1..=20).contains(&key.len()) && key.bytes().all(|ch| ch.is_ascii_digit()), "Mendel IDs must be numeric strings");
            Ok(key.to_owned())
        }).collect()
    }

    pub fn extract(source: String, keys: Vec<String>) -> Option<(Self, Value)> {
        let mut field = None;
        let bytes = source.as_bytes();
        for (at, spelling) in source.match_indices("TSDtV") {
            let end = at + spelling.len();
            let word = |ch: u8| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'$');
            let before = at.checked_sub(1).map(|i| bytes[i]);
            let after = bytes.get(end).copied();
            let name_end = if matches!(before, Some(b'\'' | b'"')) && before == after {
                end + 1
            } else if !before.is_some_and(word) && !after.is_some_and(word) {
                end
            } else {
                continue;
            };
            let Some(value) = source[name_end..].trim_start().strip_prefix(':').map(str::trim_start).filter(|text| text.starts_with('"')) else { continue };
            if field.is_some() { return None; }
            let mut json = serde_json::Deserializer::from_str(value).into_iter::<String>();
            let inner = json.next()?.ok()?;
            let start = source.len() - value.len();
            let span = start..start + json.byte_offset();
            let data: Value = serde_json::from_str(&inner).ok()?;
            field = Some((span, data));
        }
        let (span, data) = field?;
        let flags = data.get("flags")?.as_object()?;
        let selection = keys.iter().map(|key| Some((key.clone(), flags.get(key)?.clone()))).collect::<Option<Map<_, _>>>()?;
        Some((Self { source, span, data, keys }, Value::Object(selection)))
    }

    pub fn rewrite(&self, overrides: &Value) -> anyhow::Result<String> {
        let overrides = overrides.as_object().context("mendelFlags must map selected IDs to their new values")?;
        ensure!(!overrides.is_empty() && overrides.keys().all(|key| self.keys.contains(key)), "rewrite can only change the selected Mendel flags");
        let mut data = self.data.clone();
        let flags = data["flags"].as_object_mut().expect("parsed Mendel flags are an object");
        flags.extend(overrides.iter().map(|(id, value)| (id.clone(), value.clone())));
        // A JSON string embedded in a script element must never write an HTML closing tag or comment opener.
        let encoded = serde_json::to_string(&data.to_string())?.replace('<', "\\u003c");
        let mut output = String::with_capacity(self.source.len() - self.span.len() + encoded.len());
        output.push_str(&self.source[..self.span.start]);
        output.push_str(&encoded);
        output.push_str(&self.source[self.span.end..]);
        Ok(output)
    }
}
