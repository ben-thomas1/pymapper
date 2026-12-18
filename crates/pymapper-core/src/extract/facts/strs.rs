//! String sinks: how facts get their [`Sym`]s.

use std::borrow::Cow;

use unicode_normalization::{UnicodeNormalization, is_nfkc};

use crate::intern::{Interner, Sym};

/// Python compares source identifiers in NFKC. File paths, runtime strings and source
/// spans retain their original bytes. Preserve undecodable bytes in the recovering parser.
#[inline]
pub(crate) fn identifier(bytes: &[u8]) -> Cow<'_, [u8]> {
    if bytes.is_ascii() { Cow::Borrowed(bytes) } else { non_ascii(bytes) }
}

#[cold]
fn non_ascii(bytes: &[u8]) -> Cow<'_, [u8]> {
    if let Ok(text) = std::str::from_utf8(bytes) && !is_nfkc(text) {
        Cow::Owned(text.nfkc().collect::<String>().into_bytes())
    } else {
        Cow::Borrowed(bytes)
    }
}

/// Hands out a [`Sym`] for a byte span of the source being extracted.
///
/// The extractor calls [`StrSink::begin_file`] once per file, then
/// [`StrSink::sym`] for every name it records. Swapping the sink swaps what the
/// `Sym` columns mean (span index vs interned id) without changing the tables.
pub trait StrSink {
    /// A new file starts; `src` is the (possibly truncated) source.
    fn begin_file(&mut self, src: &[u8]) {
        let _ = src;
    }

    /// The id for `src[start..start + len]`.
    fn sym(&mut self, src: &[u8], start: u32, len: u32) -> Sym;

    /// A name token. Span sinks keep its spelling, semantic sinks use its normalized key.
    #[inline]
    fn ident(&mut self, src: &[u8], start: u32, len: u32) -> Sym {
        self.sym(src, start, len)
    }
}

/// Pre-interning sink: `Sym` index `i` is the `i`-th recorded span of the
/// current file. Cleared on every [`StrSink::begin_file`], so it describes the
/// last extracted file only; resolve with [`SpanStrs::text`] against that file's
/// source. 8 bytes per recorded name plus rare normalized keys, all transient.
#[derive(Default, Debug)]
pub struct SpanStrs {
    spans: Vec<(u32, u32)>,
    // Only identifiers whose semantic key differs from their source spelling.
    normalized: Vec<(Sym, Vec<u8>)>,
}

impl SpanStrs {
    pub fn new() -> SpanStrs {
        SpanStrs::default()
    }

    /// `(start, len)` byte span of `sym`.
    #[inline]
    pub fn span(&self, sym: Sym) -> (u32, u32) {
        self.spans[sym.index()]
    }

    /// The bytes of `sym` in `src` (the source of the last extracted file).
    #[inline]
    pub fn text<'s>(&self, src: &'s [u8], sym: Sym) -> &'s [u8] {
        let (s, l) = self.span(sym);
        &src[s as usize..(s + l) as usize]
    }

    /// Resolve the same semantic bytes as the interner, preserving literal strings.
    pub fn key<'a>(&'a self, src: &'a [u8], sym: Sym) -> &'a [u8] {
        match self.normalized.binary_search_by_key(&sym.index(), |(s, _)| s.index()) {
            Ok(i) => &self.normalized[i].1,
            Err(_) => self.text(src, sym),
        }
    }

    /// Number of spans recorded for the current file.
    pub fn len(&self) -> usize {
        self.spans.len()
    }

    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    /// Heap bytes reserved.
    pub fn heap_bytes(&self) -> usize {
        self.spans.capacity() * 8
            + self.normalized.capacity() * std::mem::size_of::<(Sym, Vec<u8>)>()
            + self.normalized.iter().map(|(_, s)| s.capacity()).sum::<usize>()
    }
}

impl StrSink for SpanStrs {
    #[inline]
    fn begin_file(&mut self, _src: &[u8]) {
        self.spans.clear();
        self.normalized.clear();
    }

    fn ident(&mut self, src: &[u8], start: u32, len: u32) -> Sym {
        let id = self.sym(src, start, len);
        if let Cow::Owned(key) = identifier(self.text(src, id)) {
            self.normalized.push((id, key));
        }
        id
    }

    #[inline]
    fn sym(&mut self, _src: &[u8], start: u32, len: u32) -> Sym {
        let i = self.spans.len() as u32;
        self.spans.push((start, len));
        Sym::from_index(i)
    }
}

/// Interning sink: ids are this interner's; the source may be dropped after extraction.
impl StrSink for Interner {
    #[inline]
    fn ident(&mut self, src: &[u8], start: u32, len: u32) -> Sym {
        self.intern(&identifier(&src[start as usize..(start + len) as usize]))
    }

    #[inline]
    fn sym(&mut self, src: &[u8], start: u32, len: u32) -> Sym {
        self.intern(&src[start as usize..(start + len) as usize])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalized_keys_preserve_spans_and_literal_text() {
        let src = "Ａ".as_bytes();
        let mut spans = SpanStrs::new();
        let name = spans.ident(src, 0, 3);
        let literal = spans.sym(src, 0, 3);
        assert_eq!(spans.text(src, name), src);
        assert_eq!(spans.key(src, name), b"A");
        assert_eq!(spans.key(src, literal), src);
        spans.begin_file(src);
        let literal = spans.sym(src, 0, 3);
        assert_eq!(spans.key(src, literal), src);
    }
}
