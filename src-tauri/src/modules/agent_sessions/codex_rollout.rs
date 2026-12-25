//! A paginated codex rollout as one logical stream.
//!
//! A revert does not delete history. Codex keeps the original rollout and writes a tiny new segment
//! whose `session_meta` carries `history_base`: the source rollout id, its cutoff ordinal,
//! and the byte where that ordinal begins in the source file. Everything before the cutoff plus the
//! segment is the thread; the source's tail after the cutoff is the recalled turn and is dropped.
//!
//! This module resolves that lineage and exposes the joined bytes as read, seek and line iteration
//! so every history reader can share it. A rollout without `history_base` is one region, so the
//! non-paginated path is byte-for-byte the old one.
//!
//! Lineage data is a file boundary, so it is validated before it is followed: the source has to be
//! a canonical rollout filename, inside the canonical codex home, of the same thread, with a
//! paginated session header, and the cutoff has to land on a complete line whose ordinal matches
//! exactly. Anything missing, ambiguous or out of range is refused rather than guessed.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};

use serde_json::Value;

use super::delete::validate_session_id;

/// A rollout line can be large (an inline image is megabytes), but the session header and the
/// single line a cutoff is proven against are ordinary records. This only bounds those reads.
const MAX_VALIDATE_LINE_BYTES: u64 = 8 * 1024 * 1024;
/// Keep a paginated read from materializing an unbounded byte range.
const MAX_READ_WINDOW_BYTES: u64 = 32 * 1024 * 1024;
/// A JSONL record larger than this cannot be handled without an unbounded allocation.
const MAX_LINE_BYTES: u64 = 32 * 1024 * 1024;
/// Inline images can make a single history line larger; pagination still needs the metadata, not the image bytes.
const MAX_PAGE_LINE_BYTES: u64 = 32 * 1024 * 1024;
/// How many segments a thread may chain before the shape is treated as unsupported.
const MAX_LINEAGE_DEPTH: usize = 8;
/// `sessions/YYYY/MM/DD/file` is four levels; a little slack covers archived layouts.
const MAX_WALK_DEPTH: usize = 8;
/// A session tree is tens of thousands of files at most; this stops a runaway walk.
const MAX_WALK_ENTRIES: usize = 100_000;
const SOURCE_CACHE_LIMIT: usize = 64;

/// One resolved file in the logical stream, read only through its first `length` bytes.
struct Region {
    path: PathBuf,
    length: u64,
}

/// The logical rollout: regions in thread order, joined without gaps.
pub(crate) struct Rollout {
    regions: Vec<Region>,
    /// Composite byte offset where each region starts.
    starts: Vec<u64>,
    total: u64,
    /// Stable identity of the lineage: thread, ancestor paths and cutoffs, and the current path.
    /// The current segment's length is deliberately excluded so an ordinary append keeps cursors
    /// minted before it valid, while a revert (new path or cutoff) changes this identity.
    identity: u64,
}

impl Rollout {
    /// Resolve the current rollout path into the logical stream it belongs to.
    pub(crate) fn load(current: &Path, home: &Path) -> Result<Self, String> {
        let current = std::fs::canonicalize(current).map_err(|error| {
            format!(
                "cannot resolve codex rollout {}: {error}",
                current.display()
            )
        })?;
        if !current.starts_with(home) {
            return Err(format!(
                "codex rollout {} is outside the codex home {}",
                current.display(),
                home.display(),
            ));
        }
        let length = file_len(&current)?;
        if length == 0 {
            // An empty rollout has no header to inherit; the readers already treat zero as empty.
            return Ok(Self::from_regions(Vec::new(), None));
        }
        let mut visited = HashSet::new();
        let mut thread = None;
        let regions = regions_until(home, &current, length, &mut visited, 0, &mut thread)?;
        Ok(Self::from_regions(regions, thread))
    }

    fn from_regions(regions: Vec<Region>, thread: Option<String>) -> Self {
        let mut starts = Vec::with_capacity(regions.len());
        let mut total = 0u64;
        for region in &regions {
            starts.push(total);
            total = total.saturating_add(region.length);
        }
        let identity = lineage_identity(&regions, thread.as_deref());
        Self {
            regions,
            starts,
            total,
            identity,
        }
    }

    pub(crate) fn len(&self) -> u64 {
        self.total
    }

    /// The stable identity a cursor is bound to. Equal across an ordinary append; different for a
    /// revert or any other new lineage.
    pub(crate) fn fingerprint(&self) -> u64 {
        self.identity
    }

    pub(crate) fn regions_key(&self) -> Vec<(PathBuf, u64)> {
        self.regions
            .iter()
            .map(|region| (region.path.clone(), region.length))
            .collect()
    }

    /// The bytes of a composite window, oldest first.
    pub(crate) fn read_range(&self, start: u64, end: u64) -> Result<Vec<u8>, String> {
        if end > self.total {
            return Err(format!("cursor {end} is past the end of the rollout"));
        }
        if start > end {
            return Err(format!("cursor {start} is after {end}"));
        }
        if end - start > MAX_READ_WINDOW_BYTES {
            return Err(format!(
                "codex rollout read window is larger than {} bytes",
                MAX_READ_WINDOW_BYTES
            ));
        }
        let mut out = Vec::with_capacity((end - start) as usize);
        for (index, region) in self.regions.iter().enumerate() {
            let region_start = self.starts[index];
            let region_end = region_start.saturating_add(region.length);
            if end <= region_start {
                break;
            }
            if start < region_end {
                let local_start = start.saturating_sub(region_start);
                let local_end = (end - region_start).min(region.length);
                if local_end > local_start {
                    let mut file = File::open(&region.path).map_err(|error| {
                        format!(
                            "cannot open codex rollout {}: {error}",
                            region.path.display()
                        )
                    })?;
                    file.seek(SeekFrom::Start(local_start)).map_err(|error| {
                        format!(
                            "cannot seek codex rollout {}: {error}",
                            region.path.display()
                        )
                    })?;
                    let mut buffer = vec![0u8; (local_end - local_start) as usize];
                    file.read_exact(&mut buffer).map_err(|error| {
                        format!(
                            "cannot read codex rollout {}: {error}",
                            region.path.display()
                        )
                    })?;
                    out.extend_from_slice(&buffer);
                }
            }
        }
        Ok(out)
    }

    /// The lines in `[start, end)`, oldest first, with their composite byte offsets.
    ///
    /// Include the first line whole, allowing at most one bounded line before the bounded window.
    /// A file still being appended to can end mid-line, so a trailing segment without a newline is
    /// kept only when it is complete JSON.
    pub(crate) fn read_window(&self, start: u64, end: u64) -> Result<Vec<(u64, Vec<u8>)>, String> {
        if end.saturating_sub(start) > MAX_READ_WINDOW_BYTES {
            return Err("codex rollout page window exceeds the 32 MiB read limit".into());
        }
        let (aligned_start, mut buffer) = if start == 0 || self.is_line_boundary(start)? {
            (start, Vec::new())
        } else {
            let search_start = start.saturating_sub(MAX_PAGE_LINE_BYTES);
            let mut prefix = self.read_range(search_start, start)?;
            let line_start = match prefix.iter().rposition(|byte| *byte == b'\n') {
                Some(index) => index + 1,
                None if search_start == 0 => 0,
                None => return Err("codex rollout contains a line larger than 32 MiB".into()),
            };
            prefix.drain(..line_start);
            (search_start + line_start as u64, prefix)
        };
        buffer.extend_from_slice(&self.read_range(start, end)?);
        let mut lines: Vec<(u64, Vec<u8>)> = Vec::new();
        let mut line_start = 0usize;
        for (index, &byte) in buffer.iter().enumerate() {
            if byte == b'\n' {
                if (index - line_start) as u64 > MAX_PAGE_LINE_BYTES {
                    return Err("codex rollout contains a line larger than 32 MiB".into());
                }
                lines.push((
                    aligned_start + line_start as u64,
                    buffer[line_start..index].to_vec(),
                ));
                line_start = index + 1;
            }
        }
        if line_start < buffer.len() {
            let tail = &buffer[line_start..];
            if tail.len() as u64 > MAX_PAGE_LINE_BYTES {
                return Err("codex rollout contains a line larger than 32 MiB".into());
            }
            if serde_json::from_slice::<Value>(tail).is_ok() {
                lines.push((aligned_start + line_start as u64, tail.to_vec()));
            }
        }
        lines.retain(|(_, line)| !line.is_empty());
        Ok(lines)
    }

    /// Whether the byte just before `offset` ends a line, so a cursor cannot cut one in half.
    pub(crate) fn is_line_boundary(&self, offset: u64) -> Result<bool, String> {
        if offset == 0 {
            return Ok(true);
        }
        if offset > self.total {
            return Err(format!("cursor {offset} is past the end of the rollout"));
        }
        Ok(self.byte_at(offset - 1)? == b'\n')
    }

    fn byte_at(&self, offset: u64) -> Result<u8, String> {
        let (index, local) = self
            .region_of(offset)
            .ok_or_else(|| format!("cursor {offset} is past the end of the rollout"))?;
        let region = &self.regions[index];
        let mut file = File::open(&region.path).map_err(|error| {
            format!(
                "cannot open codex rollout {}: {error}",
                region.path.display()
            )
        })?;
        file.seek(SeekFrom::Start(local)).map_err(|error| {
            format!(
                "cannot seek codex rollout {}: {error}",
                region.path.display()
            )
        })?;
        let mut byte = [0u8; 1];
        file.read_exact(&mut byte).map_err(|error| {
            format!(
                "cannot read codex rollout {}: {error}",
                region.path.display()
            )
        })?;
        Ok(byte[0])
    }

    fn region_of(&self, offset: u64) -> Option<(usize, u64)> {
        if offset >= self.total {
            return None;
        }
        let index = match self.starts.binary_search(&offset) {
            Ok(index) => index,
            Err(index) => index.checked_sub(1)?,
        };
        Some((index, offset - self.starts[index]))
    }

    /// Every line of the logical stream in order.
    pub(crate) fn for_each_line<F>(&self, f: F) -> Result<(), String>
    where
        F: FnMut(u64, &[u8]) -> bool,
    {
        self.for_each_line_from(0, f)
    }

    /// Lines from composite `start` onward. A `start` inside a line skips that partial first line.
    pub(crate) fn for_each_line_from<F>(&self, start: u64, mut f: F) -> Result<(), String>
    where
        F: FnMut(u64, &[u8]) -> bool,
    {
        if start > self.total {
            return Err(format!("cursor {start} is past the end of the rollout"));
        }
        let mut drop_first = start > 0 && !self.is_line_boundary(start)?;
        for (index, region) in self.regions.iter().enumerate() {
            let region_start = self.starts[index];
            let region_end = region_start.saturating_add(region.length);
            if start >= region_end {
                continue;
            }
            let local_start = start.saturating_sub(region_start);
            let mut file = File::open(&region.path).map_err(|error| {
                format!(
                    "cannot open codex rollout {}: {error}",
                    region.path.display()
                )
            })?;
            file.seek(SeekFrom::Start(local_start)).map_err(|error| {
                format!(
                    "cannot seek codex rollout {}: {error}",
                    region.path.display()
                )
            })?;
            let mut reader = BufReader::new(file.take(region.length - local_start));
            let mut local = local_start;
            let mut buffer = Vec::new();
            loop {
                buffer.clear();
                let read = Read::by_ref(&mut reader)
                    .take(MAX_LINE_BYTES + 1)
                    .read_until(b'\n', &mut buffer)
                    .map_err(|error| {
                        format!(
                            "cannot read codex rollout {}: {error}",
                            region.path.display()
                        )
                    })?;
                if read == 0 {
                    break;
                }
                let offset = region_start + local;
                if read as u64 > MAX_LINE_BYTES {
                    return Err(format!(
                        "codex rollout line at {offset} is larger than {} bytes",
                        MAX_LINE_BYTES
                    ));
                }
                local += read as u64;
                if drop_first {
                    drop_first = false;
                    continue;
                }
                let line = buffer.strip_suffix(b"\n").unwrap_or(&buffer);
                if !f(offset, line) {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

fn file_len(path: &Path) -> Result<u64, String> {
    std::fs::metadata(path)
        .map(|metadata| metadata.len())
        .map_err(|error| format!("cannot read codex rollout {}: {error}", path.display()))
}

/// What a cursor's lineage identity is built from.
///
/// Every ancestor contributes its path and its cutoff; the current segment contributes only its
/// path. The current length is the one thing that changes while a thread continues, so excluding it
/// is what lets an older cursor still name the same page after an append. A revert changes the
/// current path or an ancestor cutoff, so the identity changes and the old cursor is refused.
fn lineage_identity(regions: &[Region], thread: Option<&str>) -> u64 {
    let mut hasher = DefaultHasher::new();
    b"codex-rollout-lineage-v1".hash(&mut hasher);
    thread.hash(&mut hasher);
    (regions.len() as u64).hash(&mut hasher);
    let last = regions.len().saturating_sub(1);
    for (index, region) in regions.iter().enumerate() {
        region.path.hash(&mut hasher);
        if index < last {
            region.length.hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// The session header a lineage decision comes from.
struct Header {
    id: Option<String>,
    history_mode: Option<String>,
    history_base: Option<HistoryBase>,
    /// The segment's first global ordinal, when the header carries one.
    ordinal: Option<u64>,
    /// Bytes occupied by the header line, including its newline.
    line_len: u64,
}

struct HistoryBase {
    /// The source rollout id: the root thread id or a later segment's filename suffix.
    thread_id: String,
    end_ordinal_exclusive: u64,
    end_byte_offset: u64,
}

/// Build the regions for `path`, truncating it at `limit`, and fold any history it inherits.
fn regions_until(
    home: &Path,
    path: &Path,
    limit: u64,
    visited: &mut HashSet<PathBuf>,
    depth: usize,
    top_thread: &mut Option<String>,
) -> Result<Vec<Region>, String> {
    if depth > MAX_LINEAGE_DEPTH {
        return Err("the codex rollout lineage is deeper than this build supports".to_string());
    }
    let path = std::fs::canonicalize(path)
        .map_err(|error| format!("cannot resolve codex rollout {}: {error}", path.display()))?;
    if !path.starts_with(home) {
        return Err(format!(
            "codex rollout {} is outside the codex home {}",
            path.display(),
            home.display(),
        ));
    }
    if !visited.insert(path.clone()) {
        return Err("the codex rollout lineage is cyclic".to_string());
    }
    let length = file_len(&path)?;
    if limit == 0 || limit > length {
        return Err(format!(
            "the codex rollout cutoff {limit} is outside {}",
            path.display(),
        ));
    }
    let header = match read_header(&path)? {
        HeaderRead::Header(header) => header,
        HeaderRead::Missing => {
            if depth == 0 {
                // A non-empty file with no first line should not happen; keep the single-file read.
                return Ok(vec![Region {
                    path,
                    length: limit,
                }]);
            }
            return Err("the source rollout has no session header".to_string());
        }
        // A present but unusable first line is not the legacy headerless shape: refusing here is
        // what keeps a torn current segment from silently hiding the retained prefix.
        HeaderRead::NotSession => {
            return Err(format!(
                "the codex rollout {} does not start with a session header",
                path.display(),
            ))
        }
        HeaderRead::Unparsable => {
            return Err(format!(
                "the codex rollout {} starts with a line this build cannot parse",
                path.display(),
            ))
        }
        HeaderRead::Malformed(reason) => {
            return Err(format!(
                "the codex rollout {} has a malformed session header: {reason}",
                path.display(),
            ))
        }
    };
    if depth == 0 {
        *top_thread = header.id.clone();
    }
    if limit < header.line_len {
        return Err("the codex rollout cutoff includes the source session header".to_string());
    }
    let mut regions = Vec::new();
    if let Some(base) = header.history_base {
        if header.history_mode.as_deref() != Some("paginated") {
            return Err("a codex rollout with a history base is not paginated".to_string());
        }
        let Some(ordinal) = header.ordinal else {
            return Err("the codex rollout segment has no start ordinal".to_string());
        };
        if ordinal != base.end_ordinal_exclusive {
            return Err(format!(
                "the codex rollout segment starts at ordinal {ordinal} but its history base ends at {}",
                base.end_ordinal_exclusive,
            ));
        }
        let owner = top_thread
            .as_deref()
            .ok_or("the codex rollout segment has no owning thread id")?;
        let source = resolve_source(home, &path, &base, owner)?;
        let earlier = regions_until(
            home,
            &source,
            base.end_byte_offset,
            visited,
            depth + 1,
            top_thread,
        )?;
        regions.extend(earlier);
    }
    regions.push(Region {
        path,
        length: limit,
    });
    Ok(regions)
}

/// The current segment's first line, distinguished by *why* it is not a usable header.
///
/// The old `None` collapsed "empty file", "not a session header" and "torn line" together, so a
/// paginated leaf whose header was torn silently read as a single file and dropped the retained
/// prefix. The caller can now refuse a present-but-invalid header while still treating a truly
/// absent one as the legacy single-file shape.
enum HeaderRead {
    /// No first line at all.
    Missing,
    /// A present first line that is valid JSON but is not a `session_meta` record.
    NotSession,
    /// A present first line that is not valid JSON (torn or a future shape).
    Unparsable,
    /// A `session_meta` record whose fields cannot be used.
    Malformed(String),
    /// A usable session header.
    Header(Header),
}

fn read_header(path: &Path) -> Result<HeaderRead, String> {
    let file = File::open(path)
        .map_err(|error| format!("cannot open codex rollout {}: {error}", path.display()))?;
    let mut reader = BufReader::new(file).take(MAX_VALIDATE_LINE_BYTES);
    let mut buffer = Vec::new();
    let read = reader
        .read_until(b'\n', &mut buffer)
        .map_err(|error| format!("cannot read codex rollout {}: {error}", path.display()))?;
    if read == 0 {
        return Ok(HeaderRead::Missing);
    }
    let complete = buffer.last() == Some(&b'\n');
    if !complete && read as u64 >= MAX_VALIDATE_LINE_BYTES {
        return Ok(HeaderRead::Malformed(
            "the session header is larger than this build reads".to_string(),
        ));
    }
    let line = buffer.strip_suffix(b"\n").unwrap_or(&buffer);
    let Ok(value) = serde_json::from_slice::<Value>(line) else {
        return Ok(HeaderRead::Unparsable);
    };
    if value.get("type").and_then(Value::as_str) != Some("session_meta") {
        return Ok(HeaderRead::NotSession);
    }
    let Some(payload) = value.get("payload").filter(|payload| payload.is_object()) else {
        return Ok(HeaderRead::Malformed(
            "the session header has no payload object".to_string(),
        ));
    };
    let id = payload
        .get("id")
        .or_else(|| payload.get("session_id"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let history_mode = payload
        .get("history_mode")
        .and_then(Value::as_str)
        .map(str::to_string);
    let history_base = match payload.get("history_base") {
        None | Some(Value::Null) => None,
        Some(value) if value.is_object() => match parse_history_base(value) {
            Ok(base) => Some(base),
            Err(reason) => return Ok(HeaderRead::Malformed(reason)),
        },
        Some(_) => {
            return Ok(HeaderRead::Malformed(
                "the history base is not an object".to_string(),
            ))
        }
    };
    let ordinal = value.get("ordinal").and_then(Value::as_u64);
    Ok(HeaderRead::Header(Header {
        id,
        history_mode,
        history_base,
        ordinal,
        line_len: read as u64,
    }))
}

fn parse_history_base(value: &Value) -> Result<HistoryBase, String> {
    let thread_id = value
        .get("thread_id")
        .and_then(Value::as_str)
        .ok_or_else(|| "the codex history base has no thread id".to_string())?;
    let end_ordinal_exclusive = value
        .get("end_ordinal_exclusive")
        .and_then(Value::as_u64)
        .ok_or_else(|| "the codex history base has no end ordinal".to_string())?;
    let end_byte_offset = value
        .get("end_byte_offset")
        .and_then(Value::as_u64)
        .ok_or_else(|| "the codex history base has no end byte offset".to_string())?;
    Ok(HistoryBase {
        thread_id: thread_id.to_string(),
        end_ordinal_exclusive,
        end_byte_offset,
    })
}

/// Find the one source rollout a history base names.
///
/// The state database stores only the current segment, so the source is found by its canonical
/// rollout filename under the codex home and then proven by content: same owning thread, paginated header,
/// and the ordinal this history base cut before. Zero matches is missing; more than one is
/// ambiguous; neither is guessed at.
fn resolve_source(
    home: &Path,
    segment: &Path,
    base: &HistoryBase,
    owning_thread: &str,
) -> Result<PathBuf, String> {
    validate_session_id(&base.thread_id)
        .map_err(|_| format!("invalid codex history base thread id: {}", base.thread_id))?;
    if let Some(cached) = cached_source(segment) {
        if validate_source(
            &cached,
            home,
            &base.thread_id,
            owning_thread,
            base.end_ordinal_exclusive,
            base.end_byte_offset,
        )
        .is_ok()
        {
            return Ok(cached);
        }
        forget_source(segment);
    }
    let mut matches = Vec::new();
    for candidate in discover(home, &base.thread_id)? {
        if let Ok(canonical) = validate_source(
            &candidate,
            home,
            &base.thread_id,
            owning_thread,
            base.end_ordinal_exclusive,
            base.end_byte_offset,
        ) {
            if canonical != segment {
                matches.push(canonical);
            }
        }
    }
    matches.sort();
    matches.dedup();
    match matches.len() {
        0 => Err(format!(
            "cannot find the source rollout for thread {} before ordinal {}",
            base.thread_id, base.end_ordinal_exclusive,
        )),
        1 => {
            let source = matches.remove(0);
            remember_source(segment, &source);
            Ok(source)
        }
        _ => Err(format!(
            "the history base for thread {} matches more than one rollout",
            base.thread_id,
        )),
    }
}

fn validate_source(
    path: &Path,
    home: &Path,
    source_id: &str,
    owning_thread: &str,
    end_ordinal: u64,
    cutoff: u64,
) -> Result<PathBuf, String> {
    let canonical = std::fs::canonicalize(path)
        .map_err(|error| format!("cannot resolve rollout {}: {error}", path.display()))?;
    if !canonical.starts_with(home) {
        return Err("the source rollout is outside the codex home".to_string());
    }
    if !canonical.is_file() {
        return Err("the source rollout is not a file".to_string());
    }
    let name = canonical
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("the source rollout has no canonical filename")?;
    if !canonical_rollout_name(name, source_id) || !canonical_rollout_name(name, owning_thread) {
        return Err("the source rollout filename does not name the referenced segment".to_string());
    }
    if end_ordinal == 0 || cutoff == 0 {
        return Err("the history base cutoff is empty".to_string());
    }
    let length = file_len(&canonical)?;
    if cutoff > length {
        return Err("the history cutoff is past the source rollout".to_string());
    }
    let header = match read_header(&canonical)? {
        HeaderRead::Header(header) => header,
        HeaderRead::Malformed(reason) => {
            return Err(format!(
                "the source rollout has a malformed session header: {reason}"
            ))
        }
        HeaderRead::Missing | HeaderRead::NotSession | HeaderRead::Unparsable => {
            return Err("the source rollout has no session header".to_string())
        }
    };
    if header.id.as_deref() != Some(owning_thread) {
        return Err("the source rollout belongs to another thread".to_string());
    }
    if header.history_mode.as_deref() != Some("paginated") {
        return Err("the source rollout is not paginated".to_string());
    }
    if cutoff < header.line_len {
        return Err("the history cutoff includes the source session header".to_string());
    }
    let prior = if cutoff < length {
        if !is_newline_before(&canonical, cutoff)? {
            return Err("the history cutoff is not on a line boundary".to_string());
        }
        if line_ordinal_at(&canonical, cutoff)? != Some(end_ordinal) {
            return Err("the source ordinal at the history cutoff changed".to_string());
        }
        previous_line(&canonical, cutoff)?
    } else {
        if !is_newline_before(&canonical, length)? {
            return Err("the source rollout does not end on a line boundary".to_string());
        }
        previous_line(&canonical, length)?
    };
    let Some((start, end)) = prior else {
        return Err("the source rollout has no line before the cutoff".to_string());
    };
    if line_ordinal_range(&canonical, start, end)? != Some(end_ordinal - 1) {
        return Err("the source ordinal before the history cutoff changed".to_string());
    }
    Ok(canonical)
}

/// Every rollout file under the codex home whose name names this root or segment canonically.
fn discover(home: &Path, thread_id: &str) -> Result<Vec<PathBuf>, String> {
    let mut found = Vec::new();
    let mut budget = 0usize;
    for root in [home.join("sessions"), home.join("archived_sessions")] {
        if !root.is_dir() {
            continue;
        }
        walk(&root, 0, thread_id, &mut found, &mut budget)?;
    }
    Ok(found)
}

fn walk(
    dir: &Path,
    depth: usize,
    thread_id: &str,
    found: &mut Vec<PathBuf>,
    budget: &mut usize,
) -> Result<(), String> {
    if depth > MAX_WALK_DEPTH {
        return Ok(());
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return Ok(()),
    };
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "cannot read a codex session directory {}: {error}",
                dir.display()
            )
        })?;
        *budget += 1;
        if *budget > MAX_WALK_ENTRIES {
            return Err("the codex session tree is larger than this build walks".to_string());
        }
        let file_type = entry
            .file_type()
            .map_err(|error| format!("cannot read a codex session entry: {error}"))?;
        // Never follow a link: a resolved candidate must live under the home, and a linked
        // directory could lead anywhere.
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            walk(&entry.path(), depth + 1, thread_id, found, budget)?;
        } else if file_type.is_file() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if canonical_rollout_name(name, thread_id) {
                found.push(entry.path());
            }
        }
    }
    Ok(())
}

/// `rollout-YYYY-MM-DDTHH-MM-SS-<thread>[_<segment>].jsonl`, the names Codex writes.
///
/// Matched on bytes: a filename is untrusted input, and slicing a `&str` at a fixed byte can panic
/// on a non-ASCII name. A valid session id is ASCII, so byte matching is enough.
fn canonical_rollout_name(name: &str, thread_id: &str) -> bool {
    let Some(stem) = name
        .strip_suffix(".jsonl")
        .and_then(|name| name.strip_prefix("rollout-"))
    else {
        return false;
    };
    let stem = stem.as_bytes();
    let thread = thread_id.as_bytes();
    if stem.len() < 20 + thread.len() {
        return false;
    }
    if !is_timestamp(&stem[..19]) {
        return false;
    }
    if stem[19] != b'-' {
        return false;
    }
    let after = &stem[20..];
    let token = |bytes: &[u8]| {
        !bytes.is_empty()
            && bytes
                .iter()
                .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
    };
    match after.iter().position(|byte| *byte == b'_') {
        None => token(after) && after == thread,
        Some(split) => {
            let root = &after[..split];
            let segment = &after[split + 1..];
            token(root) && token(segment) && (root == thread || segment == thread)
        }
    }
}

fn is_timestamp(bytes: &[u8]) -> bool {
    bytes.len() == 19
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b'T'
        && bytes[13] == b'-'
        && bytes[16] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| matches!(index, 4 | 7 | 10 | 13 | 16) || byte.is_ascii_digit())
}

fn is_newline_before(path: &Path, offset: u64) -> Result<bool, String> {
    if offset == 0 {
        return Ok(false);
    }
    let mut file = File::open(path)
        .map_err(|error| format!("cannot open codex rollout {}: {error}", path.display()))?;
    file.seek(SeekFrom::Start(offset - 1))
        .map_err(|error| format!("cannot seek codex rollout {}: {error}", path.display()))?;
    let mut byte = [0u8; 1];
    file.read_exact(&mut byte)
        .map_err(|error| format!("cannot read codex rollout {}: {error}", path.display()))?;
    Ok(byte[0] == b'\n')
}

fn line_ordinal_at(path: &Path, offset: u64) -> Result<Option<u64>, String> {
    let length = file_len(path)?;
    if offset >= length {
        return Ok(None);
    }
    let mut file = File::open(path)
        .map_err(|error| format!("cannot open codex rollout {}: {error}", path.display()))?;
    file.seek(SeekFrom::Start(offset))
        .map_err(|error| format!("cannot seek codex rollout {}: {error}", path.display()))?;
    let mut buffer = Vec::new();
    let read = BufReader::new(file)
        .take(MAX_VALIDATE_LINE_BYTES)
        .read_until(b'\n', &mut buffer)
        .map_err(|error| format!("cannot read codex rollout {}: {error}", path.display()))?;
    if read == 0 {
        return Ok(None);
    }
    if buffer.last() != Some(&b'\n') && read as u64 >= MAX_VALIDATE_LINE_BYTES {
        return Err("the rollout line at the history cutoff is too large to validate".to_string());
    }
    let line = buffer.strip_suffix(b"\n").unwrap_or(&buffer);
    let value: Value = serde_json::from_slice(line)
        .map_err(|error| format!("cannot parse the rollout line at {offset}: {error}"))?;
    Ok(value.get("ordinal").and_then(Value::as_u64))
}

fn line_ordinal_range(path: &Path, start: u64, end: u64) -> Result<Option<u64>, String> {
    if end <= start {
        return Ok(None);
    }
    // Bind the same cap the header and cutoff-line reads use before allocating, so a multi-megabyte
    // kept line is refused instead of buffered just to read one field.
    if end - start > MAX_VALIDATE_LINE_BYTES {
        return Err(
            "the rollout line before the history cutoff is too large to validate".to_string(),
        );
    }
    let mut file = File::open(path)
        .map_err(|error| format!("cannot open codex rollout {}: {error}", path.display()))?;
    file.seek(SeekFrom::Start(start))
        .map_err(|error| format!("cannot seek codex rollout {}: {error}", path.display()))?;
    let mut buffer = vec![0u8; (end - start) as usize];
    file.read_exact(&mut buffer)
        .map_err(|error| format!("cannot read codex rollout {}: {error}", path.display()))?;
    let value: Value = serde_json::from_slice(&buffer)
        .map_err(|error| format!("cannot parse a rollout line at {start}: {error}"))?;
    Ok(value.get("ordinal").and_then(Value::as_u64))
}

/// The (start, end-without-newline) byte range of the last complete line before `boundary`.
fn previous_line(path: &Path, boundary: u64) -> Result<Option<(u64, u64)>, String> {
    let Some(newline) = last_newline_before(path, boundary)? else {
        return Ok(None);
    };
    let start = match last_newline_before(path, newline)? {
        Some(previous) => previous + 1,
        None => 0,
    };
    if start >= newline {
        return Ok(None);
    }
    Ok(Some((start, newline)))
}

fn last_newline_before(path: &Path, end: u64) -> Result<Option<u64>, String> {
    if end == 0 {
        return Ok(None);
    }
    let mut file = File::open(path)
        .map_err(|error| format!("cannot open codex rollout {}: {error}", path.display()))?;
    let mut buffer = vec![0u8; 64 * 1024];
    let mut position = end;
    while position > 0 {
        let chunk = position.min(buffer.len() as u64);
        position -= chunk;
        file.seek(SeekFrom::Start(position))
            .map_err(|error| format!("cannot seek codex rollout {}: {error}", path.display()))?;
        file.read_exact(&mut buffer[..chunk as usize])
            .map_err(|error| format!("cannot read codex rollout {}: {error}", path.display()))?;
        if let Some(index) = buffer[..chunk as usize]
            .iter()
            .rposition(|&byte| byte == b'\n')
        {
            return Ok(Some(position + index as u64));
        }
    }
    Ok(None)
}

static SOURCE_CACHE: OnceLock<Mutex<HashMap<PathBuf, PathBuf>>> = OnceLock::new();

fn cached_source(segment: &Path) -> Option<PathBuf> {
    let cache = SOURCE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    cache
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .get(segment)
        .cloned()
}

fn remember_source(segment: &Path, source: &Path) {
    let cache = SOURCE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut cache = cache.lock().unwrap_or_else(|poison| poison.into_inner());
    if cache.len() >= SOURCE_CACHE_LIMIT {
        cache.clear();
    }
    cache.insert(segment.to_path_buf(), source.to_path_buf());
}

fn forget_source(segment: &Path) {
    let cache = SOURCE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    cache
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .remove(segment);
}
