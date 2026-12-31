//! Deterministic repair of tool-call/result order in an assembled history.
//!
//! Provider APIs reject a history in which a tool result has no call, a call has
//! no result, or anything sits between a call block and its results. An
//! interrupted turn, a cleared prefix or a repeated delivery can produce each of
//! these. [`repair_tool_sequence`] fixes them in three passes:
//!
//! 1. Drop results without an open preceding call, including a second result for
//!    a call that is already answered.
//! 2. Add a stub result for every call that never got one.
//! 3. Move each result directly after the block of calls it belongs to.
//!
//! The function never reads payloads, so its statistics are safe to log. Items
//! without a tool-call id (every message stored before ids were kept) are
//! reported as [`ToolPart::Other`] and are never dropped, moved or changed.

use std::collections::HashMap;

/// Content of the result added for a call that has none.
pub const MISSING_TOOL_RESULT: &str = r#"{"status":"interrupted","reason":"missing_tool_result"}"#;

/// The role one history item plays in tool-call pairing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolPart<'a> {
    /// Any message that is not an identified tool call or result.
    Other,
    /// A tool call with this id.
    Call(&'a str),
    /// The result for the call with this id.
    Result(&'a str),
}

/// What a repair changed. Counts only, never ids or content.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RepairStats {
    /// Results dropped because no open call preceded them.
    pub orphans_removed: usize,
    /// Stub results added for unanswered calls.
    pub dangling_stubbed: usize,
    /// Results moved next to their call block.
    pub reordered: usize,
}

impl RepairStats {
    /// True when the history was already valid and is returned unchanged.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        *self == Self::default()
    }
}

/// Consecutive calls. Providers accept their results in any order after the block.
struct Block {
    calls: Vec<usize>,
    results: Vec<usize>,
}

/// Repair `items`, returning the new sequence and what changed.
///
/// `part` classifies an item and `stub` builds the missing result for a call,
/// normally with [`MISSING_TOOL_RESULT`] as its content. A later call may reuse
/// an id (some CLIs number calls per turn). A result then answers the most
/// recent block of calls that used that id.
pub fn repair_tool_sequence<T>(
    items: Vec<T>,
    part: impl for<'a> Fn(&'a T) -> ToolPart<'a>,
    stub: impl Fn(&T) -> T,
) -> (Vec<T>, RepairStats) {
    let mut stats = RepairStats::default();
    let mut blocks: Vec<Block> = Vec::new();
    let mut dropped = vec![false; items.len()];
    let mut block_of = vec![None; items.len()];
    let mut answered = vec![false; items.len()];
    {
        // Unanswered calls per id, within the latest block that used the id.
        let mut open: HashMap<&str, (usize, Vec<usize>)> = HashMap::new();
        // Block that a call may still join, and block whose results may follow here.
        let mut joinable = false;
        let mut adjacent: Option<usize> = None;
        for (index, item) in items.iter().enumerate() {
            match part(item) {
                ToolPart::Call(id) => {
                    if !joinable {
                        blocks.push(Block {
                            calls: Vec::new(),
                            results: Vec::new(),
                        });
                    }
                    let block = blocks.len() - 1;
                    blocks[block].calls.push(index);
                    block_of[index] = Some(block);
                    let entry = open.entry(id).or_default();
                    if entry.0 != block {
                        *entry = (block, Vec::new());
                    }
                    entry.1.push(index);
                    joinable = true;
                    adjacent = Some(block);
                }
                ToolPart::Result(id) => {
                    let answers = open
                        .get_mut(id)
                        .and_then(|(b, calls)| Some((calls.pop()?, *b)));
                    let Some((call, block)) = answers else {
                        dropped[index] = true;
                        stats.orphans_removed += 1;
                        continue;
                    };
                    answered[call] = true;
                    blocks[block].results.push(index);
                    joinable = false;
                    if adjacent != Some(block) {
                        stats.reordered += 1;
                    }
                }
                ToolPart::Other => {
                    joinable = false;
                    adjacent = None;
                }
            }
        }
    }
    stats.dangling_stubbed = blocks
        .iter()
        .flat_map(|b| &b.calls)
        .filter(|c| !answered[**c])
        .count();
    if stats.is_clean() {
        return (items, stats);
    }

    let mut out = Vec::with_capacity(items.len() + stats.dangling_stubbed);
    let stubs: Vec<Vec<T>> = blocks
        .iter()
        .map(|b| {
            b.calls
                .iter()
                .filter(|c| !answered[**c])
                .map(|c| stub(&items[*c]))
                .collect()
        })
        .collect();
    let mut stubs = stubs.into_iter();
    let is_result: Vec<bool> = items
        .iter()
        .map(|item| matches!(part(item), ToolPart::Result(_)))
        .collect();
    let mut slots: Vec<Option<T>> = items.into_iter().map(Some).collect();
    for index in 0..slots.len() {
        // Kept results are emitted with their block below.
        if dropped[index] || is_result[index] {
            continue;
        }
        out.extend(slots[index].take());
        let Some(block) = block_of[index].map(|b: usize| &blocks[b]) else {
            continue;
        };
        if block.calls.last() == Some(&index) {
            for result in &block.results {
                out.extend(slots[*result].take());
            }
            out.extend(stubs.next().unwrap_or_default());
        }
    }
    (out, stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `kind` is `call`, `result`, or a chat role. `id` is `None` on legacy items.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Item {
        kind: &'static str,
        id: Option<&'static str>,
        content: String,
    }

    fn item(kind: &'static str, id: Option<&'static str>) -> Item {
        Item {
            kind,
            id,
            content: format!("{kind} \u{e9} {id:?}\n"),
        }
    }
    fn call(id: &'static str) -> Item {
        item("call", Some(id))
    }
    fn result(id: &'static str) -> Item {
        item("result", Some(id))
    }
    fn user() -> Item {
        item("user", None)
    }
    fn reply() -> Item {
        item("assistant", None)
    }
    fn stubbed(id: &'static str) -> Item {
        Item {
            kind: "result",
            id: Some(id),
            content: MISSING_TOOL_RESULT.into(),
        }
    }
    fn stats(orphans_removed: usize, dangling_stubbed: usize, reordered: usize) -> RepairStats {
        RepairStats {
            orphans_removed,
            dangling_stubbed,
            reordered,
        }
    }

    /// Repairs, and checks on every case that a second repair changes nothing.
    fn repair(items: Vec<Item>) -> (Vec<Item>, RepairStats) {
        fn run(items: Vec<Item>) -> (Vec<Item>, RepairStats) {
            repair_tool_sequence(
                items,
                |i| match (i.kind, i.id) {
                    ("call", Some(id)) => ToolPart::Call(id),
                    ("result", Some(id)) => ToolPart::Result(id),
                    _ => ToolPart::Other,
                },
                |c| stubbed(c.id.unwrap()),
            )
        }
        let (once, stats) = run(items);
        let (twice, again) = run(once.clone());
        assert!(again.is_clean(), "{again:?}");
        assert_eq!(once, twice);
        (once, stats)
    }

    #[test]
    fn clean_history_is_unchanged() {
        for history in [
            vec![],
            vec![user(), reply()],
            vec![user(), call("a"), result("a"), reply(), user()],
            // Parallel calls may be answered in any order.
            vec![
                user(),
                call("a"),
                call("b"),
                result("b"),
                result("a"),
                reply(),
            ],
            vec![call("a"), result("a"), call("b"), result("b")],
            // A later turn may number its calls from the start again.
            vec![call("a"), result("a"), user(), call("a"), result("a")],
        ] {
            let (out, changed) = repair(history.clone());
            assert_eq!(out, history);
            assert!(changed.is_clean());
        }
    }

    #[test]
    fn orphan_results_are_dropped() {
        let (out, changed) = repair(vec![
            result("gone"),
            user(),
            call("a"),
            result("x"),
            result("a"),
        ]);
        assert_eq!(out, [user(), call("a"), result("a")]);
        assert_eq!(changed, stats(2, 0, 0));
        // A result before its call is an orphan, so the call is dangling.
        let (out, changed) = repair(vec![result("a"), call("a")]);
        assert_eq!(out, [call("a"), stubbed("a")]);
        assert_eq!(changed, stats(1, 1, 0));
    }

    #[test]
    fn duplicate_results_keep_the_first() {
        let second = Item {
            content: "second".into(),
            ..result("a")
        };
        let (out, changed) = repair(vec![
            call("a"),
            result("a"),
            second.clone(),
            reply(),
            second,
        ]);
        assert_eq!(out, [call("a"), result("a"), reply()]);
        assert_eq!(changed, stats(2, 0, 0));
    }

    #[test]
    fn dangling_calls_get_a_bounded_stub() {
        let (out, changed) = repair(vec![user(), call("a"), user()]);
        assert_eq!(out, [user(), call("a"), stubbed("a"), user()]);
        assert_eq!(changed, stats(0, 1, 0));

        let (out, changed) = repair(vec![call("a"), call("b"), call("c"), result("b"), user()]);
        assert_eq!(
            out,
            [
                call("a"),
                call("b"),
                call("c"),
                result("b"),
                stubbed("a"),
                stubbed("c"),
                user()
            ]
        );
        assert_eq!(changed, stats(0, 2, 0));
    }

    #[test]
    fn interleaved_messages_move_after_the_results() {
        let system = item("system", None);
        let (out, changed) = repair(vec![
            call("a"),
            user(),
            result("a"),
            system.clone(),
            reply(),
        ]);
        assert_eq!(out, [call("a"), result("a"), user(), system, reply()]);
        assert_eq!(changed, stats(0, 0, 1));

        // The late result goes back to its own block, not the nearest one.
        let (out, changed) = repair(vec![
            call("a"),
            call("b"),
            result("a"),
            call("c"),
            result("b"),
            result("c"),
        ]);
        assert_eq!(
            out,
            [
                call("a"),
                call("b"),
                result("a"),
                result("b"),
                call("c"),
                result("c")
            ]
        );
        assert_eq!(changed, stats(0, 0, 1));

        let (out, changed) = repair(vec![call("a"), user(), call("b"), result("a"), result("b")]);
        assert_eq!(
            out,
            [call("a"), result("a"), user(), call("b"), result("b")]
        );
        assert_eq!(changed, stats(0, 0, 1));
    }

    #[test]
    fn legacy_items_without_ids_are_never_touched() {
        let old = vec![
            item("result", None),
            user(),
            item("call", None),
            user(),
            item("result", None),
        ];
        let (out, changed) = repair(old.clone());
        assert_eq!(out, old);
        assert!(changed.is_clean());
    }

    #[test]
    fn a_reused_id_answers_the_latest_call() {
        let (out, changed) = repair(vec![call("a"), user(), call("a"), result("a")]);
        assert_eq!(
            out,
            [call("a"), stubbed("a"), user(), call("a"), result("a")]
        );
        assert_eq!(changed, stats(0, 1, 0));
        // Two calls sharing an id in one block each keep a result.
        let (out, changed) = repair(vec![call("a"), call("a"), result("a")]);
        assert_eq!(out, [call("a"), call("a"), result("a"), stubbed("a")]);
        assert_eq!(changed, stats(0, 1, 0));
    }

    /// Every sequence of up to six items over a small alphabet ends up valid.
    #[test]
    fn every_short_sequence_repairs_to_a_valid_history() {
        let alphabet = [call("a"), call("b"), result("a"), result("b"), user()];
        for len in 0..=6u32 {
            for mut code in 0..alphabet.len().pow(len) {
                let mut items = Vec::new();
                for _ in 0..len {
                    items.push(alphabet[code % alphabet.len()].clone());
                    code /= alphabet.len();
                }
                let users = items.iter().filter(|i| i.kind == "user").count();
                let calls = items.iter().filter(|i| i.kind == "call").count();
                let (out, _) = repair(items);
                assert_eq!(out.iter().filter(|i| i.kind == "user").count(), users);
                assert_eq!(out.iter().filter(|i| i.kind == "call").count(), calls);
                let mut open: Vec<&str> = Vec::new();
                for i in &out {
                    match i.kind {
                        "call" => open.extend(i.id),
                        "result" => {
                            let at = open
                                .iter()
                                .position(|id| Some(*id) == i.id)
                                .expect("orphan");
                            open.remove(at);
                        }
                        _ => assert!(open.is_empty(), "{out:?}"),
                    }
                }
                assert!(open.is_empty(), "{out:?}");
            }
        }
    }
}
