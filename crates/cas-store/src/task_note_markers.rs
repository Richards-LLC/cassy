//! The task timeline is an untrusted text sink. Marker lines are reserved for
//! the explicit trusted append used by artifact publication and attested
//! proposal rendering.

use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::HashSet;
use std::ops::Range;

const PROVENANCE_BLOCKS: &[(&str, &str)] = &[
    (
        "--- BEGIN SERVER-ATTESTED PROPOSAL PROVENANCE ---",
        "--- END SERVER-ATTESTED PROPOSAL PROVENANCE ---",
    ),
    (
        "--- BEGIN CLIENT-ASSERTED PROPOSAL PROVENANCE ---",
        "--- END CLIENT-ASSERTED PROPOSAL PROVENANCE ---",
    ),
];

fn is_proof_line(line: &str) -> bool {
    line.starts_with("ARTIFACT_PROOF:") || line.starts_with("QA_PASS_PROOF:")
        || line.starts_with("QA_EVIDENCE_PROOF:")
        || line.starts_with("QA_BATCH_RECEIPT_PROOF:")
        || line.starts_with("RELEASE_VERDICT_PROOF:")
        || line.starts_with("FAST_LANE_PROOF:")
}

pub fn is_reserved_line(line: &str) -> bool {
    is_proof_line(line) || PROVENANCE_BLOCKS
            .iter()
            .any(|(begin, end)| line.starts_with(begin) || line.starts_with(end))
}

/// Exact text delimited by line boundaries, including multi-line receipts.
pub(crate) fn contains_complete_lines(notes: &str, text: &str) -> bool {
    std::iter::once(0)
        .chain(notes.match_indices('\n').map(|(offset, _)| offset + 1))
        .any(|start| {
            notes[start..]
                .strip_prefix(text)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('\n'))
        })
}

fn is_timestamped_note(text: &str) -> bool {
    text.starts_with('[')
        && text.get(17..18) == Some("]")
        && text.get(1..17).is_some_and(|timestamp| {
            chrono::NaiveDateTime::parse_from_str(timestamp, "%Y-%m-%d %H:%M").is_ok()
        })
}

/// Keep a timestamped timeline entry's paragraphs and proof lines together.
/// Untimestamped preambles and rendered provenance retain paragraph boundaries.
pub fn note_blocks(notes: &str) -> Vec<&str> {
    let mut blocks = Vec::new();
    let mut start = 0;
    for (offset, _) in notes.match_indices("\n\n") {
        let next = &notes[offset + 2..];
        if is_timestamped_note(next)
            || next.lines().next().is_some_and(is_proof_line)
            || PROVENANCE_BLOCKS.iter().any(|(begin, _)| next.starts_with(begin))
            || !is_timestamped_note(notes[start..offset].trim())
        {
            blocks.push(notes[start..offset].trim());
            start = offset + 2;
        }
    }
    blocks.push(notes[start..].trim());
    blocks.into_iter().filter(|block| !block.is_empty()).collect()
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum GateKind {
    PredictedImpact,
    DeliveredImpact,
}

struct GateBlock<'a> {
    kind: GateKind,
    stamp: &'a str,
    revision: i64,
    range: Range<usize>,
}

const SNAPSHOT: &str = "[CAS_GATE_SNAPSHOT ";
const END_SNAPSHOT: &str = "[CAS_GATE_SNAPSHOT_END]";
const PREDICTED_IMPACT: &str = "Predicted QA impact (paths named in title, description, design and proof targets; not a delivery diff):";
const PREDICTION_UNAVAILABLE: &str = "Predicted QA impact unavailable (non-blocking): ";
const DELIVERED_IMPACT: &str = "Authoritative QA impact @";
const LEDGER_GUIDANCE: &str = "Record one ledger row per live journey: PASS, FAIL, NOT A ROUTE, or NOT EXERCISED: <reason>.";

pub fn gate_snapshot_body(kind: GateKind, text: &str) -> String {
    let key = match kind {
        GateKind::PredictedImpact => "predicted-impact",
        GateKind::DeliveredImpact => "delivered-impact",
    };
    let revision = chrono::Utc::now().timestamp_micros();
    format!("{SNAPSHOT}{key} {revision}]\n{}\n{END_SNAPSHOT}", text.trim_end())
}

fn snapshot_header(line: &str) -> Option<(GateKind, i64)> {
    let (key, revision) = line.strip_prefix(SNAPSHOT)?.strip_suffix(']')?.split_once(' ')?;
    let kind = match key {
        "predicted-impact" => GateKind::PredictedImpact,
        "delivered-impact" => GateKind::DeliveredImpact,
        _ => return None,
    };
    Some((kind, revision.parse().ok()?))
}

fn gate_blocks(notes: &str) -> Vec<GateBlock<'_>> {
    if !notes.contains(SNAPSHOT) && !notes.contains("QA impact") {
        return Vec::new();
    }
    let mut blocks = Vec::new();
    let mut pending: Option<(GateBlock<'_>, Option<bool>)> = None;
    let mut offset = 0;
    let mut boundary = true;
    let mut stamp = "";
    let mut revision = i64::MIN;
    let mut allow_legacy_prediction = true;
    for line in notes.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let line = line.strip_suffix('\n').unwrap_or(line);
        let timestamped = boundary && is_timestamped_note(line);
        if timestamped {
            stamp = &line[1..17];
            revision = chrono::NaiveDateTime::parse_from_str(stamp, "%Y-%m-%d %H:%M")
                .map_or(i64::MIN, |at| at.and_utc().timestamp_micros());
            pending = None;
            let rest = &line[18..];
            allow_legacy_prediction = rest == " START CONTEXT" || rest.starts_with(" Published artifact ");
        }
        if is_reserved_line(line) {
            pending = None;
        }
        let header = if timestamped { line[18..].trim_start() } else { line };
        let predicted = timestamped || (boundary && allow_legacy_prediction);
        let kind = if predicted && (header == PREDICTED_IMPACT || header.starts_with(PREDICTION_UNAVAILABLE)) {
            Some(GateKind::PredictedImpact)
        } else if timestamped && header.strip_prefix(DELIVERED_IMPACT)
            .and_then(|head| head.strip_suffix(':'))
            .is_some_and(|head| head.len() == 40 && head.bytes().all(|byte| byte.is_ascii_hexdigit()))
        {
            Some(GateKind::DeliveredImpact)
        } else {
            None
        };
        let stamped = timestamped.then(|| snapshot_header(header)).flatten();
        if let Some((kind, revision)) = stamped.or_else(|| kind.map(|kind| (kind, revision))) {
            let block = GateBlock { kind, stamp, revision, range: start..start + line.len() };
            if header.starts_with(PREDICTION_UNAVAILABLE) {
                blocks.push(block);
                pending = None;
            } else {
                pending = Some((block, if stamped.is_some() { None } else { Some(false) }));
            }
        } else if let Some((_, legacy_table)) = &mut pending {
            let complete = match legacy_table {
                None => line == END_SNAPSHOT,
                Some(has_table) => {
                    *has_table |= line.starts_with("| Journey | Status | Share | ");
                    *has_table && line == LEDGER_GUIDANCE
                }
            };
            if complete {
                let (mut block, _) = pending.take().unwrap();
                block.range.end = start + line.len();
                blocks.push(block);
            }
        }
        boundary = line.is_empty();
    }
    blocks
}

pub fn is_gate_snapshot(block: &str) -> bool {
    gate_blocks(block).iter().any(|gate| gate.range == (0..block.len()))
}

fn gate_snapshot_text(note: &str) -> Option<(GateKind, i64, &str)> {
    let (header, text) = note.split_once('\n')?;
    let (kind, revision) = snapshot_header(header.get(18..)?.trim_start())?;
    Some((kind, revision, text.strip_suffix(END_SNAPSHOT)?.strip_suffix('\n')?))
}

/// Refresh the latest slot without moving later progress or proof notes.
pub(crate) fn replace_gate_snapshot(notes: &str, candidate: &str) -> Option<String> {
    let (kind, revision, text) = gate_snapshot_text(candidate)?;
    let current = gate_blocks(notes).into_iter()
        .filter(|gate| gate.kind == kind)
        .max_by_key(|gate| gate.revision)?;
    let mut next = notes.to_owned();
    if revision >= current.revision
        && gate_snapshot_text(&notes[current.range.clone()]).is_none_or(|(_, _, old)| old != text)
    {
        next.replace_range(current.range, candidate);
    }
    Some(next)
}

/// Older databases may still contain repeated, prose-heavy QA tables.
/// Keep their headings and the delivery SHA. The notes reader retains the original.
pub fn gate_notes_for_show(notes: &str, raw: bool) -> Cow<'_, str> {
    let mut history = compact_gate_notes(notes);
    if raw || !history.contains("Invariants and evidence required") {
        return history;
    }
    let tables: Vec<_> = gate_blocks(&history).into_iter().filter_map(|gate| {
        let start = gate.range.start;
        let block = &history[gate.range];
        let table = block.find("| Journey | Status | Share | Invariants and evidence required |")?;
        let end = block.strip_suffix(END_SNAPSHOT).unwrap_or(block).len();
        Some(start + table..start + end)
    }).collect();
    for table in tables.into_iter().rev() {
        history.to_mut().replace_range(table, "Saved QA table available with include_qa_impact=true.\n");
    }
    history
}

pub fn compact_gate_notes(notes: &str) -> Cow<'_, str> {
    let gates = gate_blocks(notes);
    let mut latest = std::collections::BTreeMap::new();
    for (index, gate) in gates.iter().enumerate() {
        match latest.entry(gate.kind) {
            std::collections::btree_map::Entry::Vacant(entry) => { entry.insert(index); }
            std::collections::btree_map::Entry::Occupied(mut entry) if gates[*entry.get()].revision <= gate.revision => {
                entry.insert(index);
            }
            _ => {}
        }
    }
    let legacy = |gate: &GateBlock<'_>| !is_timestamped_note(&notes[gate.range.clone()]);
    let obsolete = gates.iter().enumerate()
        .filter(|(index, gate)| latest[&gate.kind] != *index || legacy(gate))
        .map(|(_, gate)| gate.range.clone());
    let mut compacted = remove_note_ranges(notes, obsolete);
    for index in latest.into_values() {
        let gate = &gates[index];
        if legacy(gate) {
            let stamp = if gate.stamp.is_empty() { "0001-01-01 00:00" } else { gate.stamp };
            let next = compacted.to_mut();
            if !next.is_empty() { next.push_str("\n\n"); }
            next.push_str(&format!("[{stamp}] {}", &notes[gate.range.clone()]));
        }
    }
    compacted
}

fn remove_note_ranges(notes: &str, ranges: impl DoubleEndedIterator<Item = Range<usize>>) -> Cow<'_, str> {
    let mut next = Cow::Borrowed(notes);
    for mut range in ranges.rev() {
        if next[range.end..].starts_with("\n\n") {
            range.end += next[range.end..].bytes().take_while(|byte| *byte == b'\n').count();
        } else if next[..range.start].ends_with("\n\n") {
            range.start -= 2;
            if &next[range.end..] == "\n" { range.end += 1; }
        }
        next.to_mut().replace_range(range, "");
    }
    next
}

/// A trusted artifact receipt upgrades only its exact, complete raw copy.
/// Different enriched receipts and unrelated proof lines remain untouched.
pub(crate) fn replace_raw_artifact_note(notes: &str, receipt: &str) -> Option<String> {
    if !is_timestamped_note(receipt)
        || !receipt.lines().any(|line| line.starts_with("ARTIFACT_PROOF:"))
    {
        return None;
    }
    let raw = receipt.lines()
        .filter(|line| !line.starts_with("ARTIFACT_PROOF:"))
        .collect::<Vec<_>>().join("\n");
    let blocks = note_blocks(notes);
    let copies = blocks.iter()
        .filter(|block| **block == raw)
        .map(|block| {
            // note_blocks borrows complete slices of notes. Keep their byte
            // ranges so replacing a duplicate leaves all other text intact.
            let start = block.as_ptr() as usize - notes.as_ptr() as usize;
            start..start + block.len()
        }).collect::<Vec<_>>();
    if copies.is_empty() {
        return None;
    }
    // cas-3588: an untimestamped paragraph glued after the enriched copy on
    // this machine does not make it a different entry.
    let mut enriched_exists = blocks.iter().any(|block| {
        block.strip_prefix(receipt).is_some_and(|tail| tail.is_empty() || tail.starts_with("\n\n"))
    });
    let mut next = notes.to_string();
    for mut range in copies.into_iter().rev() {
        if enriched_exists {
            if next[range.end..].starts_with("\n\n") {
                range.end += 2;
            } else if range.start >= 2 {
                range.start -= 2;
            }
            next.replace_range(range, "");
        } else {
            next.replace_range(range, receipt);
            enriched_exists = true;
        }
    }
    Some(next)
}

const COMPACTED_BLOCKS: &str = "COMPACTED_BLOCKS: ";

/// Identity of one note block across machines (GH #2309).
pub fn block_fingerprint(block: &str) -> String {
    format!("{:x}", Sha256::digest(block.trim().as_bytes()))[..16].to_string()
}

pub fn is_compaction_note(block: &str) -> bool {
    is_timestamped_note(block) && block.lines().any(|line| line.starts_with(COMPACTED_BLOCKS))
}

/// The retained record of a notes compaction: where the removed blocks were
/// archived, and a fingerprint for each so any copy of them is recognized.
pub fn compaction_note(at: &str, archive_sha256: &str, archive: &str, archived: &[&str]) -> String {
    let bytes: usize = archived.iter().map(|block| block.len()).sum();
    let fingerprints = archived.iter().map(|block| block_fingerprint(block)).collect::<Vec<_>>();
    format!(
        "[{at}] 🗜 NOTES_COMPACTED: archived {} blocks ({bytes} bytes) sha256={archive_sha256} archive={archive}\n{COMPACTED_BLOCKS}{}",
        archived.len(),
        fingerprints.join(" "),
    )
}

/// Fingerprints of every block that a compaction in `notes` archived.
pub fn compacted_fingerprints(notes: &str) -> HashSet<String> {
    note_blocks(notes).into_iter().filter(|block| is_compaction_note(block))
        .flat_map(|block| block.lines())
        .filter_map(|line| line.strip_prefix(COMPACTED_BLOCKS))
        .flat_map(str::split_whitespace)
        .map(str::to_string)
        .collect()
}

/// A block an earlier compaction archived: a peer's older copy must not bring
/// it back. Proof lines and the compaction records themselves are never dropped.
pub fn is_compacted_away(block: &str, archived: &HashSet<String>) -> bool {
    !archived.is_empty()
        && !is_compaction_note(block)
        && !block.lines().any(is_reserved_line)
        && archived.contains(&block_fingerprint(block))
}

pub fn remove_compacted_blocks<'a>(notes: &'a str, archived: &HashSet<String>) -> Cow<'a, str> {
    if archived.is_empty() {
        return Cow::Borrowed(notes);
    }
    let ranges = note_blocks(notes).into_iter().filter(|block| is_compacted_away(block, archived)).map(|block| {
        let start = block.as_ptr() as usize - notes.as_ptr() as usize;
        start..start + block.len()
    });
    remove_note_ranges(notes, ranges)
}

/// GH #2309: a trusted compaction record removes the blocks it archived in the
/// same write, leaving every other block (a concurrent append) in place.
pub(crate) fn replace_compaction(notes: &str, note: &str) -> Option<String> {
    if !is_compaction_note(note) {
        return None;
    }
    let archived = compacted_fingerprints(note);
    let mut next = remove_compacted_blocks(notes, &archived).into_owned();
    if !note_blocks(&next).contains(&note) {
        if !next.is_empty() {
            next.push_str("\n\n");
        }
        next.push_str(note);
    }
    Some(next)
}

/// A park's evidence-sync summary: its timestamped header, then the manifest.
pub fn is_evidence_sync_block(block: &str) -> bool {
    let mut lines = block.lines();
    is_timestamped_note(block)
        && lines.next().and_then(|line| line.get(18..))
            .is_some_and(|rest| rest.trim_start().starts_with("Evidence synced for review on "))
        && lines.next().is_some_and(|line| line.starts_with("EVIDENCE_SYNC: "))
}

/// GH #2322: a park's evidence-sync note supersedes every earlier one (readers
/// take only the newest manifest), so a retried park replaces it.
pub(crate) fn replace_evidence_sync(notes: &str, note: &str) -> Option<String> {
    let is_sync = is_evidence_sync_block;
    if !is_sync(note) {
        return None;
    }
    let mut next = notes.to_string();
    for block in note_blocks(notes).into_iter().rev().filter(|block| is_sync(block)) {
        let start = block.as_ptr() as usize - notes.as_ptr() as usize;
        let mut range = start..start + block.len();
        if next[range.end..].starts_with("\n\n") {
            range.end += 2;
        } else if range.start >= 2 {
            range.start -= 2;
        }
        next.replace_range(range, "");
    }
    if next.len() == notes.len() {
        return None;
    }
    if !next.is_empty() {
        next.push_str("\n\n");
    }
    next.push_str(note);
    Some(next)
}

fn provenance_blocks(notes: &str) -> Vec<Range<usize>> {
    let mut blocks = Vec::new();
    let mut open = None;
    let mut offset = 0;
    for line in notes.split_inclusive('\n') {
        let text = line.trim_end_matches(['\n', '\r']);
        if let Some((_, end)) = PROVENANCE_BLOCKS.iter().find(|(begin, _)| *begin == text) {
            open = Some((offset, *end));
        } else if let Some((start, end)) = open {
            if text == end {
                blocks.push(start..offset + line.trim_end_matches('\n').len());
                open = None;
            } else if is_reserved_line(text) {
                open = None;
            }
        }
        offset += line.len();
    }
    blocks
}

pub fn replace_rendered_provenance(notes: &str, rendered: &str) -> String {
    let retained = notes
        .split("\n\n")
        .filter(|paragraph| {
            let paragraph = paragraph.trim();
            !((paragraph.starts_with("--- BEGIN SERVER-ATTESTED PROPOSAL PROVENANCE ---")
                && paragraph.ends_with("--- END SERVER-ATTESTED PROPOSAL PROVENANCE ---"))
                || (paragraph.starts_with("--- BEGIN CLIENT-ASSERTED PROPOSAL PROVENANCE ---")
                    && paragraph.ends_with("--- END CLIENT-ASSERTED PROPOSAL PROVENANCE ---")))
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    if retained.trim().is_empty() {
        rendered.to_string()
    } else {
        format!("{}\n\n{rendered}", retained.trim_end())
    }
}

/// Preserve stored artifact lines and whole, unchanged provenance blocks.
/// Pull can reorder note blocks, and a concurrent append can change their
/// surrounding text, so prior notes cannot be matched as one contiguous span.
pub fn neutralize_new_markers<'a>(notes: &'a str, previous: Option<&str>) -> Cow<'a, str> {
    let prior_markers: HashSet<&str> = previous
        .into_iter()
        .flat_map(str::lines)
        .filter(|line| is_proof_line(line))
        .collect();
    let preserved_blocks = provenance_blocks(notes)
        .into_iter()
        .filter(|range| {
            previous.is_some_and(|prior| contains_complete_lines(prior, &notes[range.clone()]))
        })
        .collect::<Vec<_>>();
    let mut out = String::new();
    let mut changed = false;
    let mut offset = 0;
    for line in notes.split_inclusive('\n') {
        let text = line.trim_end_matches(['\n', '\r']);
        if is_reserved_line(text)
            && !prior_markers.contains(text)
            && !preserved_blocks.iter().any(|range| range.contains(&offset))
        {
            out.push(' ');
            changed = true;
        }
        out.push_str(line);
        offset += line.len();
    }
    if changed { Cow::Owned(out) } else { Cow::Borrowed(notes) }
}
