//! Minimal NBT support for network use (nameless root tag) and text components.

use crate::codec::Reader;
use crate::{ProtocolError, Result};

const TAG_END: u8 = 0;
const TAG_BYTE: u8 = 1;
const TAG_INT: u8 = 3;
const TAG_LONG: u8 = 4;
const TAG_STRING: u8 = 8;
const TAG_LIST: u8 = 9;
const TAG_COMPOUND: u8 = 10;

/// An NBT value. Only the tag types Vanadite currently produces are modelled.
#[derive(Debug, Clone, PartialEq)]
pub enum Tag {
    Byte(i8),
    Int(i32),
    Long(i64),
    String(String),
    List(Vec<Tag>),
    Compound(Vec<(String, Tag)>),
}

impl Tag {
    fn id(&self) -> u8 {
        match self {
            Tag::Byte(_) => TAG_BYTE,
            Tag::Int(_) => TAG_INT,
            Tag::Long(_) => TAG_LONG,
            Tag::String(_) => TAG_STRING,
            Tag::List(_) => TAG_LIST,
            Tag::Compound(_) => TAG_COMPOUND,
        }
    }

    /// Writes the network form: tag id followed by the payload, without a root name.
    pub fn write_network(&self, out: &mut Vec<u8>) {
        out.push(self.id());
        self.write_payload(out);
    }

    fn write_payload(&self, out: &mut Vec<u8>) {
        match self {
            Tag::Byte(v) => out.push(*v as u8),
            Tag::Int(v) => out.extend_from_slice(&v.to_be_bytes()),
            Tag::Long(v) => out.extend_from_slice(&v.to_be_bytes()),
            Tag::String(s) => write_mutf8(out, s),
            Tag::List(items) => {
                out.push(items.first().map_or(TAG_END, Tag::id));
                out.extend_from_slice(&(items.len() as i32).to_be_bytes());
                for item in items {
                    item.write_payload(out);
                }
            }
            Tag::Compound(entries) => {
                for (name, tag) in entries {
                    out.push(tag.id());
                    write_mutf8(out, name);
                    tag.write_payload(out);
                }
                out.push(TAG_END);
            }
        }
    }
}

/// Java's "modified UTF-8": NUL is two bytes and supplementary characters are encoded as
/// surrogate pairs of three bytes each.
fn write_mutf8(out: &mut Vec<u8>, s: &str) {
    let mut bytes = Vec::with_capacity(s.len());
    for unit in s.encode_utf16() {
        match unit {
            0x0001..=0x007f => bytes.push(unit as u8),
            0x0000 | 0x0080..=0x07ff => {
                bytes.push(0xc0 | (unit >> 6) as u8);
                bytes.push(0x80 | (unit & 0x3f) as u8);
            }
            _ => {
                bytes.push(0xe0 | (unit >> 12) as u8);
                bytes.push(0x80 | ((unit >> 6) & 0x3f) as u8);
                bytes.push(0x80 | (unit & 0x3f) as u8);
            }
        }
    }
    let len = bytes.len().min(u16::MAX as usize);
    out.extend_from_slice(&(len as u16).to_be_bytes());
    out.extend_from_slice(&bytes[..len]);
}

/// Skips one network NBT value (used to step over NBT fields we do not interpret yet).
pub fn skip_network(r: &mut Reader<'_>) -> Result<()> {
    let id = r.u8()?;
    skip_payload(r, id, 0)
}

fn skip_payload(r: &mut Reader<'_>, id: u8, depth: usize) -> Result<()> {
    if depth > 512 {
        return Err(ProtocolError::InvalidValue("NBT nesting too deep"));
    }
    let fixed = |n: usize, r: &mut Reader<'_>| r.take(n).map(|_| ());
    match id {
        TAG_END => Ok(()),
        1 => fixed(1, r),
        2 => fixed(2, r),
        3 | 5 => fixed(4, r),
        4 | 6 => fixed(8, r),
        7 | 11 | 12 => {
            let len = i32::from_be_bytes(r.array()?);
            let size = match id {
                7 => 1,
                11 => 4,
                _ => 8,
            };
            let len = usize::try_from(len)
                .map_err(|_| ProtocolError::InvalidValue("NBT array length"))?;
            fixed(
                len.checked_mul(size)
                    .ok_or(ProtocolError::InvalidValue("NBT array length"))?,
                r,
            )
        }
        TAG_STRING => {
            let len = u16::from_be_bytes(r.array()?) as usize;
            fixed(len, r)
        }
        TAG_LIST => {
            let elem = r.u8()?;
            let len = i32::from_be_bytes(r.array()?).max(0) as usize;
            if len > r.remaining() {
                return Err(ProtocolError::UnexpectedEof);
            }
            (0..len).try_for_each(|_| skip_payload(r, elem, depth + 1))
        }
        TAG_COMPOUND => loop {
            let elem = r.u8()?;
            if elem == TAG_END {
                return Ok(());
            }
            let name_len = u16::from_be_bytes(r.array()?) as usize;
            fixed(name_len, r)?;
            skip_payload(r, elem, depth + 1)?;
        },
        _ => Err(ProtocolError::InvalidValue("NBT tag id")),
    }
}

/// A chat text component, serialized as network NBT.
#[derive(Debug, Clone, PartialEq)]
pub struct Text {
    text: String,
    color: Option<&'static str>,
    extra: Vec<Text>,
    /// Translation key shown in the client's language instead of `text`.
    translate: Option<String>,
    /// Arguments of a translated text.
    with: Vec<Text>,
}

impl Text {
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            color: None,
            extra: Vec::new(),
            translate: None,
            with: Vec::new(),
        }
    }

    /// A text the client translates, e.g. `container.crafting`.
    pub fn translated(key: impl Into<String>) -> Self {
        Self {
            text: String::new(),
            color: None,
            extra: Vec::new(),
            translate: Some(key.into()),
            with: Vec::new(),
        }
    }

    /// A translated text with arguments, e.g. `death.attack.fall` with the player name.
    pub fn translated_with(key: impl Into<String>, args: Vec<Text>) -> Self {
        Self {
            with: args,
            ..Self::translated(key)
        }
    }

    pub fn colored(text: impl Into<String>, color: &'static str) -> Self {
        Self {
            text: text.into(),
            color: Some(color),
            extra: Vec::new(),
            translate: None,
            with: Vec::new(),
        }
    }

    pub fn append(mut self, other: Text) -> Self {
        self.extra.push(other);
        self
    }

    pub fn to_tag(&self) -> Tag {
        if let Some(key) = &self.translate {
            let mut entries = vec![("translate".to_owned(), Tag::String(key.clone()))];
            if !self.with.is_empty() {
                entries.push((
                    "with".to_owned(),
                    Tag::List(self.with.iter().map(Text::to_compound).collect()),
                ));
            }
            return Tag::Compound(entries);
        }
        if self.color.is_none() && self.extra.is_empty() {
            return Tag::String(self.text.clone());
        }
        let mut entries = vec![("text".to_owned(), Tag::String(self.text.clone()))];
        if let Some(c) = self.color {
            entries.push(("color".to_owned(), Tag::String(c.to_owned())));
        }
        if !self.extra.is_empty() {
            entries.push((
                "extra".to_owned(),
                Tag::List(self.extra.iter().map(|t| t.to_compound()).collect()),
            ));
        }
        Tag::Compound(entries)
    }

    fn to_compound(&self) -> Tag {
        match self.to_tag() {
            Tag::String(s) => Tag::Compound(vec![("text".to_owned(), Tag::String(s))]),
            other => other,
        }
    }

    /// The text without formatting (for logs).
    pub fn to_plain(&self) -> String {
        let mut s = match &self.translate {
            Some(key) if self.with.is_empty() => key.clone(),
            Some(key) => format!(
                "{key} ({})",
                self.with
                    .iter()
                    .map(Text::to_plain)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            None => self.text.clone(),
        };
        for e in &self.extra {
            s.push_str(&e.to_plain());
        }
        s
    }

    /// JSON form, used by the status response.
    pub fn to_json(&self) -> String {
        fn esc(s: &str) -> String {
            let mut o = String::with_capacity(s.len() + 2);
            o.push('"');
            for c in s.chars() {
                match c {
                    '"' => o.push_str("\\\""),
                    '\\' => o.push_str("\\\\"),
                    '\n' => o.push_str("\\n"),
                    c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
                    c => o.push(c),
                }
            }
            o.push('"');
            o
        }
        let mut s = format!("{{\"text\":{}", esc(&self.text));
        if let Some(c) = self.color {
            s.push_str(&format!(",\"color\":{}", esc(c)));
        }
        if !self.extra.is_empty() {
            let parts: Vec<String> = self.extra.iter().map(Text::to_json).collect();
            s.push_str(&format!(",\"extra\":[{}]", parts.join(",")));
        }
        s.push('}');
        s
    }
}

impl crate::Encode for Text {
    fn encode(&self, out: &mut Vec<u8>) {
        self.to_tag().write_network(out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_is_a_string_tag() {
        let mut out = Vec::new();
        Text::plain("Hi").to_tag().write_network(&mut out);
        assert_eq!(out, vec![TAG_STRING, 0, 2, b'H', b'i']);
    }

    #[test]
    fn compound_can_be_skipped() {
        let mut out = Vec::new();
        Text::colored("Vanadite", "gold")
            .append(Text::plain("!"))
            .to_tag()
            .write_network(&mut out);
        out.push(0xAA);
        let mut r = Reader::new(&out);
        skip_network(&mut r).expect("valid nbt");
        assert_eq!(r.take_rest(), &[0xAA]);
    }

    #[test]
    fn modified_utf8() {
        let mut out = Vec::new();
        write_mutf8(&mut out, "\0é😀");
        // NUL (2) + é (2) + surrogate pair (3 + 3)
        assert_eq!(u16::from_be_bytes([out[0], out[1]]), 10);
    }

    #[test]
    fn json_escaping() {
        assert_eq!(Text::plain("a\"b").to_json(), r#"{"text":"a\"b"}"#);
    }
}
