//! Where a document's embedded chunks fall. Whole sections are packed up to
//! a budget; only a section longer than the budget is cut inside itself,
//! at the last paragraph, line, sentence or word break before the limit,
//! and its pieces overlap. A chunk therefore names the sections it covers.
//!
//! An item (a message) always starts a chunk of its own, so a Meaning hit,
//! which lands on the first item its chunk covers, lands on the one it
//! matched. Packing messages up to the budget instead puts a dozen or more
//! in one chunk, whose vector is then about all of them: in the search
//! eval a query about one exchange scored lower against it than against
//! the exchange's own message, and found fewer targets further from where
//! they sit. A chunk per message costs about 2.4 times the chunks of
//! packing to the budget. A heading of level one or two
//! inside a section starts a chunk too, so an edit under one heading moves
//! only the chunks under it, unless the chunk so far holds less than a
//! quarter of the budget: then it takes the heading in, so a page's facts
//! line stays with its title.
//!
//! The budget is in the model's own tokens, counted by its tokenizer: 900,
//! with 135 of overlap. The model reads 2,048, so a chunk and the
//! title, facts line or envelope in front of it fit however dense its text
//! is. A budget in bytes let a chunk of links, codes or encoded data run
//! past the model's window, which then read only its first part.

use anyhow::{Context, Result};

pub const MAX_TOKENS: usize = 900;
pub const OVERLAP_TOKENS: usize = 135;

/// Where each of a text's tokens ends, as a byte offset into it, the last
/// at its end: the model's tokenizer (`datalib_embedder::Tokenizer::ends`).
pub type TokenEnds<'a> = &'a (dyn Fn(&str) -> Result<Vec<usize>> + Sync);

/// A stand-in for the model's tokenizer, for a test that needs one: a
/// token every four bytes, about what English text costs.
pub fn four_bytes_a_token(text: &str) -> Result<Vec<usize>> {
    Ok((1..=text.len().div_ceil(4))
        .map(|i| (i * 4).min(text.len()))
        .collect())
}

/// A span of a node, its sections laid end to end, in bytes, and the
/// first and last of its sections the span reaches into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chunk {
    pub start: usize,
    pub end: usize,
    pub first_section: usize,
    pub last_section: usize,
}

/// blake3 of exactly what the model is shown for a chunk
/// ([`crate::prompt::document`]: the prompt's frame, the document's title,
/// the chunk's text), as hex. Its vector is kept under this and the
/// model's name, so a chunk whose prompt is unchanged keeps its vector
/// wherever it moves.
pub fn chunk_hash(title: &str, text: &str) -> String {
    let prompt = crate::prompt::document(text, Some(title));
    blake3::hash(prompt.as_bytes()).to_hex().to_string()
}

/// A chunk with exactly what the model is shown for it, and that prompt's
/// [`chunk_hash`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompted {
    pub chunk: Chunk,
    pub hash: String,
    pub prompt: String,
}

/// What a node's chunks take from outside it: its document's title and
/// head, and where it sits among the document's nodes.
#[derive(Debug, Clone, Copy)]
pub struct Frame<'a> {
    pub title: &'a str,
    /// The document's head ([`crate::text::head`]): a page's facts line.
    pub head: Option<&'a str>,
    /// Its text opens the document, which already says the head, so its
    /// first chunk is not given it twice.
    pub opens: bool,
    /// Another node of the document has a chunk, so a chunk holding the
    /// head alone is dropped: every other chunk says it.
    pub crowded: bool,
}

impl<'a> Frame<'a> {
    /// The frame of a document cut as one node.
    pub fn whole(title: &'a str, head: Option<&'a str>) -> Self {
        Frame {
            title,
            head,
            opens: true,
            crowded: false,
        }
    }
}

/// Each chunk of a node's sections with its prompt: [`chunks`] then
/// [`prompts`]. The embed step cuts and files chunks with this, and later
/// shows the model what [`prompts`] makes of the spans it filed, so the
/// two never disagree.
pub fn prompted(
    frame: Frame,
    sections: &[crate::IndexSection],
    ends: TokenEnds,
) -> Result<Vec<Prompted>> {
    let cut = chunks(frame, sections, ends)?;
    prompts(frame, sections, &cut)
}

/// Where a node's chunks fall, counted in `ends`'s tokens: the one part
/// of chunking that needs the model's tokenizer. A chunk holding the
/// document's head alone is dropped when its document has another.
pub fn chunks(
    frame: Frame,
    sections: &[crate::IndexSection],
    ends: TokenEnds,
) -> Result<Vec<Chunk>> {
    let texts: Vec<(&str, &[usize])> = sections
        .iter()
        .map(|s| (s.text.as_str(), s.parts.as_slice()))
        .collect();
    let items: Vec<bool> = sections.iter().map(|s| s.lead.is_some()).collect();
    let whole: String = texts.iter().map(|(t, _)| *t).collect();
    let head = frame.head.map(str::trim).filter(|h| !h.is_empty());
    let mut chunks = chunks_within(&texts, &items, MAX_TOKENS, OVERLAP_TOKENS, ends)?;
    if chunks.len() > 1 || frame.crowded {
        chunks.retain(|c| Some(whole[c.start..c.end].trim()) != head);
    }
    Ok(chunks)
}

/// Each of `chunks` with its prompt: the chunk's text, after the
/// document's head (a page's facts line) and the lead of the item it
/// starts inside, so a piece cut from the middle of a long page still
/// says what the page is, and one from a long message who wrote it and
/// when. The document's text opens with its head, so its first chunk is
/// not given it twice. No tokenizer: a span filed earlier is shown to
/// the model by this alone. Fails on a span the sections do not hold.
pub fn prompts(
    frame: Frame,
    sections: &[crate::IndexSection],
    chunks: &[Chunk],
) -> Result<Vec<Prompted>> {
    let whole: String = sections.iter().map(|s| s.text.as_str()).collect();
    let mut starts = Vec::with_capacity(sections.len());
    let mut at = 0;
    for s in sections {
        starts.push(at);
        at += s.text.len();
    }
    let head = frame.head.map(str::trim).filter(|h| !h.is_empty());
    chunks
        .iter()
        .map(|&chunk| {
            let span = whole
                .get(chunk.start..chunk.end)
                .with_context(|| format!("a chunk at {chunk:?} the node does not hold"))?;
            let section = sections
                .get(chunk.first_section)
                .with_context(|| format!("a chunk at {chunk:?} the node does not hold"))?;
            let lead = section
                .lead
                .as_deref()
                .filter(|_| chunk.start > starts[chunk.first_section]);
            let head = head.filter(|_| chunk.start > 0 || !frame.opens);
            let text: String = [head, lead, Some(span)]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join("\n\n");
            Ok(Prompted {
                chunk,
                hash: chunk_hash(frame.title, &text),
                prompt: crate::prompt::document(&text, Some(frame.title)),
            })
        })
        .collect()
}

/// `items[i]`: section `i` starts an item, which breaks a chunk as a
/// heading does. Each section comes with where its parts start
/// ([`crate::IndexSection::parts`]). `max` and `overlap` are in tokens.
fn chunks_within(
    sections: &[(&str, &[usize])],
    items: &[bool],
    max: usize,
    overlap: usize,
    ends: TokenEnds,
) -> Result<Vec<Chunk>> {
    let mut out = Vec::new();
    // The chunk being packed, and its tokens so far.
    let mut open: Option<(Chunk, usize)> = None;
    let mut at = 0;
    for (i, &(text, parts)) in sections.iter().enumerate() {
        let base = at;
        at += text.len();
        let mut item_start = items.get(i).copied().unwrap_or(false);
        for (s, e, heading) in segments(text, parts) {
            let piece = &text[s..e];
            let (start, end) = (base + s, base + e);
            if piece.trim().is_empty() {
                continue;
            }
            let new_item = std::mem::take(&mut item_start);
            let full_enough = open.as_ref().is_some_and(|(_, t)| *t >= max / 4);
            if new_item || (heading && full_enough) {
                out.extend(open.take().map(|(c, _)| c));
            }
            let piece_ends = ends(piece)?;
            let tokens = piece_ends.len();
            if tokens > max {
                out.extend(open.take().map(|(c, _)| c));
                out.extend(
                    cut(piece, &piece_ends, max, overlap)
                        .into_iter()
                        .map(|(ps, pe)| Chunk {
                            start: start + ps,
                            end: start + pe,
                            first_section: i,
                            last_section: i,
                        }),
                );
                continue;
            }
            if let Some((c, t)) = open.as_mut().filter(|(_, t)| *t + tokens <= max) {
                c.end = end;
                c.last_section = i;
                *t += tokens;
                continue;
            }
            out.extend(open.take().map(|(c, _)| c));
            open = Some((
                Chunk {
                    start,
                    end,
                    first_section: i,
                    last_section: i,
                },
                tokens,
            ));
        }
    }
    out.extend(open.map(|(c, _)| c));
    Ok(out)
}

/// `text` split where each of its parts starts: `(start, end, starts a
/// part)`.
fn segments(text: &str, parts: &[usize]) -> Vec<(usize, usize, bool)> {
    let starts = |at: usize| parts.contains(&at);
    let mut out = Vec::new();
    let mut from = 0;
    for &p in parts.iter().filter(|&&p| p > 0 && p < text.len()) {
        if p > from {
            out.push((from, p, starts(from)));
            from = p;
        }
    }
    if text.len() > from {
        out.push((from, text.len(), starts(from)));
    }
    out
}

/// `text` in pieces of at most `max` of its tokens (`ends`, where each one
/// ends), cut at a break in the last fifth before the limit, each starting
/// `overlap` tokens before the last one ended, on character boundaries.
fn cut(text: &str, ends: &[usize], max: usize, overlap: usize) -> Vec<(usize, usize)> {
    let mut pieces = Vec::new();
    let mut from = 0;
    // The first token that ends past `from`.
    let mut first = 0;
    while ends.len() - first > max {
        let limit = ends[first + max - 1];
        let hi = floor_boundary(text, limit);
        let lo = floor_boundary(text, ends[first + max - max / 5 - 1]).max(from);
        let mut to = break_in(text, lo.min(hi), hi);
        if to <= from {
            to = ceil_boundary(text, limit);
        }
        pieces.push((from, to));
        let reached = ends.partition_point(|&e| e <= to);
        let back = reached.saturating_sub(overlap);
        let next = ceil_boundary(text, if back == 0 { 0 } else { ends[back - 1] });
        from = if next > from { next } else { to };
        first = ends.partition_point(|&e| e <= from);
    }
    pieces.push((from, text.len()));
    pieces
}

/// The end of the last break in `text[lo..hi]`, the strongest kind found,
/// or `hi` when there is none.
fn break_in(text: &str, lo: usize, hi: usize) -> usize {
    let window = &text[lo..hi];
    ["\n\n", "\n", ". ", " "]
        .iter()
        .find_map(|b| window.rfind(b).map(|i| lo + i + b.len()))
        .unwrap_or(hi)
}

pub(crate) fn floor_boundary(s: &str, i: usize) -> usize {
    let mut i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil_boundary(s: &str, i: usize) -> usize {
    let mut i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every byte a token, so a budget here reads as bytes.
    fn bytes(text: &str) -> Result<Vec<usize>> {
        Ok((1..=text.len()).collect())
    }

    /// Where a test's text starts a part: each line opening a heading of
    /// level one or two outside a code fence, as a renderer would say.
    fn parts_of(text: &str) -> Vec<usize> {
        let (mut at, mut fenced, mut parts) = (0, false, Vec::new());
        for line in text.split_inclusive('\n') {
            if line.starts_with("```") {
                fenced = !fenced;
            } else if !fenced && (line.starts_with("# ") || line.starts_with("## ")) {
                parts.push(at);
            }
            at += line.len();
        }
        parts
    }

    fn parted<'a>(texts: &[&'a str]) -> Vec<(&'a str, Vec<usize>)> {
        texts.iter().map(|t| (*t, parts_of(t))).collect()
    }

    fn within(texts: &[&str], items: &[bool], max: usize, overlap: usize) -> Vec<Chunk> {
        let parted = parted(texts);
        let sections: Vec<(&str, &[usize])> =
            parted.iter().map(|(t, p)| (*t, p.as_slice())).collect();
        chunks_within(&sections, items, max, overlap, &bytes).unwrap()
    }

    fn spans(sections: &[&str], max: usize, overlap: usize) -> Vec<(usize, usize, usize, usize)> {
        within(sections, &[], max, overlap)
            .into_iter()
            .map(|c| (c.start, c.end, c.first_section, c.last_section))
            .collect()
    }

    /// A long message cut into several chunks: each piece after the first
    /// repeats who wrote it and when, and the first does not say it twice.
    #[test]
    fn a_chunk_cut_from_inside_an_item_repeats_its_envelope() {
        let lead = "Will Riker — Tue 3 Mar 2026 14:05".to_string();
        let body = "The away team reports all clear. ".repeat(300);
        let sections = vec![crate::IndexSection {
            order_key: String::new(),
            parts: Vec::new(),
            uuid: Some("m1".into()),
            text: format!("{lead}\n\n{body}\n\n"),
            lead: Some(lead.clone()),
        }];
        let got = prompted(
            Frame::whole("Ten Forward", None),
            &sections,
            &four_bytes_a_token,
        )
        .unwrap();
        assert!(got.len() > 1, "{} chunks", got.len());
        for (i, p) in got.iter().enumerate() {
            let text = p.prompt.split(" | text: ").nth(1).unwrap();
            assert!(text.starts_with(&lead), "chunk {i}: {text:.80}");
            assert_eq!(text.matches(lead.as_str()).count(), 1, "chunk {i}");
            assert_eq!(p.hash, chunk_hash("Ten Forward", text));
        }
    }

    /// What an embed shows the model is made from the spans it filed, with
    /// no tokenizer: every prompt, head and lead included, is the one
    /// the cut made, and a span the document does not hold is refused.
    #[test]
    fn a_filed_span_makes_the_prompt_it_was_cut_with() {
        let head = "Source: subspace relay";
        let lead = "Will Riker — Tue 3 Mar 2026 14:05".to_string();
        let sections = vec![
            crate::IndexSection {
                order_key: String::new(),
                parts: Vec::new(),
                uuid: None,
                text: format!("{head}\n\n"),
                lead: None,
            },
            crate::IndexSection {
                order_key: String::new(),
                parts: Vec::new(),
                uuid: Some("m1".into()),
                text: format!(
                    "{lead}\n\n{}",
                    "The away team reports all clear. ".repeat(300)
                ),
                lead: Some(lead.clone()),
            },
        ];
        let cut = prompted(
            Frame::whole("Ten Forward", Some(head)),
            &sections,
            &four_bytes_a_token,
        )
        .unwrap();
        assert!(cut.len() > 2, "{} chunks", cut.len());
        let spans: Vec<Chunk> = cut.iter().map(|p| p.chunk).collect();
        assert_eq!(
            prompts(Frame::whole("Ten Forward", Some(head)), &sections, &spans).unwrap(),
            cut
        );
        let past_the_end = Chunk {
            start: 0,
            end: 1 << 20,
            first_section: 0,
            last_section: 1,
        };
        assert!(prompts(
            Frame::whole("Ten Forward", Some(head)),
            &sections,
            &[past_the_end]
        )
        .is_err());
    }

    fn page_text(prompt: &str) -> &str {
        prompt.split(" | text: ").nth(1).unwrap()
    }

    /// A long page's facts line was only in its first chunk, so the rest
    /// of the page was embedded without saying what it was (its source,
    /// repository, calendar). Every chunk now opens with it, once.
    #[test]
    fn every_chunk_of_a_long_page_opens_with_its_facts() {
        let head = "Source: github\nRepository: ncc-1701/engineering";
        let body = "Recalibrate the warp coils before the next run.\n\n".repeat(200);
        let sections = vec![crate::IndexSection {
            order_key: String::new(),
            parts: Vec::new(),
            uuid: None,
            text: format!("{head}\n\n{body}"),
            lead: None,
        }];
        let got = prompted(
            Frame::whole("Warp core tuning", Some(head)),
            &sections,
            &four_bytes_a_token,
        )
        .unwrap();
        assert!(got.len() > 2, "{} chunks", got.len());
        for (i, p) in got.iter().enumerate() {
            let text = page_text(&p.prompt);
            assert!(text.starts_with(head), "chunk {i}: {text:.80}");
            assert_eq!(text.matches(head).count(), 1, "chunk {i}");
            assert_eq!(p.hash, chunk_hash("Warp core tuning", text));
        }
    }

    /// A page whose heading opens a piece longer than a chunk: the facts
    /// line before the heading stood as a chunk of its own, saying nothing
    /// but the facts. It goes, and the chunks after carry the facts.
    #[test]
    fn a_chunk_holding_only_the_facts_is_dropped() {
        let head = "Source: datalib";
        let table = "| Table | `ingest/entities.doltlite_db#crew` | 1701 rows |\n".repeat(120);
        let sections = vec![
            crate::IndexSection {
                order_key: String::new(),
                parts: Vec::new(),
                uuid: None,
                text: String::new(),
                lead: None,
            },
            crate::IndexSection {
                order_key: String::new(),
                parts: vec![head.len() + 2],
                uuid: None,
                text: format!("{head}\n\nenterprise — storage\n\n{table}"),
                lead: None,
            },
        ];
        let with_head = prompted(
            Frame::whole("enterprise storage", Some(head)),
            &sections,
            &four_bytes_a_token,
        )
        .unwrap();
        let without = prompted(
            Frame::whole("enterprise storage", None),
            &sections,
            &four_bytes_a_token,
        )
        .unwrap();
        assert_eq!(
            page_text(&without[0].prompt).trim(),
            head,
            "the case staged"
        );
        assert_eq!(with_head.len(), without.len() - 1);
        for (i, p) in with_head.iter().enumerate() {
            let text = page_text(&p.prompt);
            assert!(text.starts_with(head), "chunk {i}: {text:.80}");
            assert_ne!(text.trim(), head, "chunk {i}");
        }
    }

    /// Every item starts a chunk, so a Meaning hit lands on the message it
    /// matched, however short; text that starts no item (a page's body)
    /// still packs.
    #[test]
    fn every_item_starts_a_chunk() {
        let long = "a".repeat(400);
        let texts = [long.as_str(), long.as_str(), "b\n", "c\n"];
        let items = [true, true, true, true];
        let got: Vec<(usize, usize)> = within(&texts, &items, 1000, 100)
            .iter()
            .map(|c| (c.first_section, c.last_section))
            .collect();
        assert_eq!(got, [(0, 0), (1, 1), (2, 2), (3, 3)]);
        let unbroken: Vec<(usize, usize)> = within(&texts, &[], 1000, 100)
            .iter()
            .map(|c| (c.first_section, c.last_section))
            .collect();
        assert_eq!(unbroken, [(0, 3)]);
    }

    /// A chunk of links and codes was within the old budget in bytes but
    /// past the model's window, so the model read only its start. The
    /// budget is the tokenizer's count now: text that costs a token a byte
    /// is cut four times smaller than prose.
    #[test]
    fn dense_text_is_cut_by_its_tokens_not_its_bytes() {
        let dense = "x1f/".repeat(1000);
        let sections = [crate::IndexSection {
            order_key: String::new(),
            parts: Vec::new(),
            uuid: None,
            text: dense.clone(),
            lead: None,
        }];
        let got = prompted(Frame::whole("Codes", None), &sections, &bytes).unwrap();
        assert!(
            got.len() >= dense.len() / MAX_TOKENS,
            "{} chunks",
            got.len()
        );
        for p in &got {
            assert!(p.chunk.end - p.chunk.start <= MAX_TOKENS, "{:?}", p.chunk);
        }
        assert_eq!(got.last().unwrap().chunk.end, dense.len());
    }

    #[test]
    fn short_sections_pack_into_one_chunk() {
        assert_eq!(
            spans(&["head\n", "one\n", "two\n"], 100, 10),
            [(0, 13, 0, 2)]
        );
    }

    #[test]
    fn a_full_chunk_closes_at_a_section_boundary() {
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let c = "c".repeat(40);
        assert_eq!(
            spans(&[&a, &b, &c], 100, 10),
            [(0, 80, 0, 1), (80, 120, 2, 2)]
        );
    }

    #[test]
    fn a_blank_section_starts_no_chunk() {
        assert_eq!(spans(&["", "  \n", "words"], 100, 10), [(3, 8, 2, 2)]);
        assert!(spans(&[], 100, 10).is_empty());
    }

    /// A message longer than the budget is cut inside itself, at a
    /// paragraph break when one is near the limit, and the pieces overlap
    /// and cover all of it; its neighbours keep chunks of their own.
    #[test]
    fn a_long_section_is_cut_at_a_paragraph_and_overlaps() {
        let long = format!("{}\n\n{}", "x".repeat(90), "y".repeat(60));
        let got = spans(&["before", &long, "after"], 100, 20);
        assert_eq!(got[0], (0, 6, 0, 0));
        assert_eq!(got[1], (6, 6 + 92, 1, 1), "cut after the blank line");
        assert_eq!(got[2].0, 6 + 92 - 20, "the next piece overlaps");
        assert_eq!(got[2].1, 6 + long.len());
        assert_eq!(got[3], (6 + long.len(), 6 + long.len() + 5, 2, 2));
        assert!(got.iter().all(|(s, e, _, _)| e - s <= 100));
    }

    #[test]
    fn a_cut_never_splits_a_character() {
        let long = "é".repeat(300);
        let pieces = cut(&long, &bytes(&long).unwrap(), 101, 15);
        assert!(pieces.len() > 1);
        for (s, e) in &pieces {
            assert!(long.is_char_boundary(*s) && long.is_char_boundary(*e));
            assert!(e - s <= 101);
        }
        assert_eq!(pieces.last().unwrap().1, long.len());
    }

    #[test]
    fn a_heading_inside_a_section_starts_a_chunk() {
        let first = format!("## One\n{}\n", "a".repeat(60));
        let second = format!("## Two\n{}\n", "b".repeat(60));
        let doc = format!("{first}{second}");
        assert_eq!(
            spans(&[&doc], 200, 10),
            [(0, first.len(), 0, 0), (first.len(), doc.len(), 0, 0)]
        );
    }

    #[test]
    fn a_heading_section_closes_the_open_chunk() {
        let a = "a".repeat(60);
        let b = "# Notes\nmore".to_string();
        assert_eq!(spans(&[&a, &b], 200, 10), [(0, 60, 0, 0), (60, 72, 1, 1)]);
    }

    /// A facts line ahead of the title is too small to stand alone, and a
    /// `###`, or a `#` inside a code fence, is no chunk boundary.
    #[test]
    fn small_chunks_deep_headings_and_fenced_lines_take_the_heading_in() {
        let doc = "Source: Notion\n\n# Title\ntext\n### Deep\nmore\n```\n# shell comment\n```\n";
        assert_eq!(spans(&[doc], 200, 10), [(0, doc.len(), 0, 0)]);
    }

    /// An edit under one heading leaves the chunks under the others as
    /// they were, though it changes what comes after it.
    #[test]
    fn an_edit_under_one_heading_moves_only_its_chunks() {
        let body = |t: &str| format!("{}\n", t.repeat(60));
        let before = format!("# A\n{}# B\n{}# C\n{}", body("a"), body("b"), body("c"));
        let after = format!("# A\n{}# B\n{}# C\n{}", body("a"), body("bb"), body("c"));
        let texts = |d: &str| -> Vec<String> {
            spans(&[d], 200, 10)
                .into_iter()
                .map(|(s, e, _, _)| d[s..e].to_string())
                .collect()
        };
        let (old, new) = (texts(&before), texts(&after));
        assert_eq!(old.len(), 3);
        assert_eq!(new.len(), 3);
        assert_eq!(old[0], new[0]);
        assert_ne!(old[1], new[1]);
        assert_eq!(old[2], new[2]);
    }

    #[test]
    fn a_chunk_hash_is_the_hash_of_its_prompt() {
        let prompt = crate::prompt::document("x", Some("T"));
        assert_eq!(
            chunk_hash("T", "x"),
            blake3::hash(prompt.as_bytes()).to_hex().to_string()
        );
        assert_ne!(chunk_hash("T", "x"), chunk_hash("U", "x"));
    }
}
