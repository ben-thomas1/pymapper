//! First-party Jupyter notebooks. Only Python code cells enter the ordinary
//! parser, in document order. Keep raw bytes for the normal disk cache stamp
//! and recover one-based cell coordinates on demand when reporting sites.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use super::events::DiagKind;
use crate::intern::FxHashMap;
use crate::jsonread::{Reader, Result};

/// Includes attachments and outputs. Never let a single notebook grow the
/// per-thread source buffer without bound.
pub(crate) const MAX_BYTES: usize = 8 << 20;
const MAX_CELLS: u32 = 16_384;

#[derive(Default)]
pub(crate) struct Notebook {
    pub code: Vec<u8>,
    pub problem: Option<(DiagKind, u32)>,
    // (first line of a code cell in the virtual source, cell in the document)
    starts: Vec<(u32, u32)>,
}

#[inline]
pub fn is_notebook(path: &Path) -> bool {
    path.as_os_str().as_encoded_bytes().ends_with(b".ipynb")
}

pub(crate) fn decode(raw: &[u8], oversized: bool) -> Notebook {
    let error = |kind| Notebook { problem: Some((kind, 1)), ..Notebook::default() };
    if oversized || raw.len() > MAX_BYTES {
        return error(DiagKind::NotebookTooLarge);
    }
    if std::str::from_utf8(raw).is_err() {
        return error(DiagKind::InvalidNotebook);
    }
    parse(&mut Reader::new(raw)).unwrap_or_else(|_| error(DiagKind::InvalidNotebook))
}

fn parse(r: &mut Reader<'_>) -> Result<Notebook> {
    let mut notebook = Notebook::default();
    let mut key = Vec::new();
    let mut first = true;
    let mut cells = false;
    let mut python = true;
    r.begin_object()?;
    while r.next_key(first, &mut key)? {
        first = false;
        match &key[..] {
            b"cells" if !cells => {
                cells = true;
                read_cells(r, &mut notebook)?;
            }
            b"cells" => return r.err("one cells array"),
            b"metadata" if r.peek() == Some(b'{') => python &= python_metadata(r)?,
            _ => r.skip()?,
        }
    }
    r.end()?;
    if !cells {
        return r.err("notebook cells");
    }
    if !python {
        return Ok(Notebook { problem: Some((DiagKind::NonPythonNotebook, 1)), ..Notebook::default() });
    }
    Ok(notebook)
}

fn python_metadata(r: &mut Reader<'_>) -> Result<bool> {
    let mut key = Vec::new();
    let mut value = Vec::new();
    let mut first = true;
    let mut python = true;
    r.begin_object()?;
    while r.next_key(first, &mut key)? {
        first = false;
        let field = match &key[..] {
            b"language_info" => b"name".as_slice(),
            b"kernelspec" => b"language".as_slice(),
            _ => { r.skip()?; continue; }
        };
        let mut start = true;
        r.begin_object()?;
        while r.next_key(start, &mut key)? {
            start = false;
            if key == field && r.peek() == Some(b'"') {
                r.string(&mut value)?;
                python &= value.eq_ignore_ascii_case(b"python") || value.eq_ignore_ascii_case(b"python3");
            } else {
                r.skip()?;
            }
        }
    }
    Ok(python)
}

fn read_cells(r: &mut Reader<'_>, notebook: &mut Notebook) -> Result<()> {
    let mut key = Vec::new();
    let mut kind = Vec::new();
    let mut part = Vec::new();
    let mut source = Vec::new();
    let mut cell = 0;
    let mut line = 1u32;
    r.begin_array()?;
    while r.next_item(cell == 0)? {
        if cell == MAX_CELLS {
            return r.err("at most 16384 notebook cells");
        }
        cell += 1;
        kind.clear();
        source.clear();
        let mut first = true;
        let mut have_source = false;
        r.begin_object()?;
        while r.next_key(first, &mut key)? {
            first = false;
            match &key[..] {
                b"cell_type" => r.string(&mut kind)?,
                b"source" => {
                    have_source = true;
                    if r.peek() == Some(b'[') {
                        r.begin_array()?;
                        let mut start = true;
                        while r.next_item(start)? {
                            start = false;
                            r.string(&mut part)?;
                            source.extend_from_slice(&part);
                        }
                    } else {
                        r.string(&mut source)?;
                    }
                }
                _ => r.skip()?,
            }
        }
        if matches!(&kind[..], b"markdown" | b"raw") {
            continue;
        }
        if kind != b"code" || !have_source {
            notebook.problem.get_or_insert((DiagKind::InvalidNotebook, line.saturating_sub(1).max(1)));
            continue;
        }
        // Joined source and the cell map must count CR, LF and CRLF alike.
        if source.contains(&b'\r') {
            for i in 0..source.len() {
                if source[i] == b'\r' && source.get(i + 1) != Some(&b'\n') {
                    source[i] = b'\n';
                }
            }
        }
        let magic = source.trim_ascii_start().starts_with(b"%%");
        if source.is_empty() {
            continue;
        }
        notebook.starts.push((line, cell));
        for row in source.split_inclusive(|&b| b == b'\n') {
            let bare = row.trim_ascii_start();
            if magic || matches!(bare.first(), Some(b'%' | b'!' | b'?')) {
                notebook.problem.get_or_insert((DiagKind::NotebookMagic, line));
                notebook.code.push(b'\n');
            } else {
                notebook.code.extend_from_slice(row);
                if !row.ends_with(b"\n") {
                    notebook.code.push(b'\n');
                }
            }
            line += 1;
        }
    }
    Ok(())
}

fn read_notebook(path: &Path) -> io::Result<Notebook> {
    let mut raw = Vec::new();
    File::open(path)?.take(MAX_BYTES as u64 + 1).read_to_end(&mut raw)?;
    Ok(decode(&raw, false))
}

/// The same source bytes that the parser saw, including virtual notebook lines.
pub fn read_source(path: &Path) -> io::Result<Vec<u8>> {
    if is_notebook(path) {
        read_notebook(path).map(|n| n.code)
    } else {
        std::fs::read(path)
    }
}

/// A report keeps only the line map of each notebook it actually displays.
#[derive(Default)]
pub struct Locations(FxHashMap<PathBuf, Vec<(u32, u32)>>);

impl Locations {
    pub fn cell(&mut self, path: &Path, line: u32) -> Option<(u32, u32)> {
        if !is_notebook(path) || line == 0 {
            return None;
        }
        if !self.0.contains_key(path) {
            let starts = read_notebook(path).map(|n| n.starts).unwrap_or_default();
            self.0.insert(path.to_owned(), starts);
        }
        let starts = self.0.get(path)?;
        let i = starts.partition_point(|&(start, _)| start <= line);
        let &(start, cell) = starts.get(i.checked_sub(1)?)?;
        Some((cell, line - start + 1))
    }
}
