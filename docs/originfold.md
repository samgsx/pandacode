# OriginFold

Reversible conversation folding that keeps the prompt-cache prefix intact.
Engine slice of [#396](https://github.com/aicodeking/pandacode/issues/396)
(part of the [#393](https://github.com/aicodeking/pandacode/issues/393) epic).

## What this adds

`src-tauri/src/originfold.rs` — a standalone, model-free, deterministic
engine:

- **Token estimation** (`estimate_tokens`): word-level and CJK-aware — one
  token per CJK character, whitespace-separated words otherwise. No model
  call; same input, same number.
- **Thresholds**: `nudge_at = 0.45`, `emergency_at = 0.9` (per-mille ratios,
  integer-only), conversations under 20,000 tokens never touched. The window
  comes from the session's `context_window`; a zero window is an error, not a
  fold.
- **The fold pass** (`fold`): the consumed history between the system message
  and the recent zone is replaced by one summary message at the same
  position. The recent zone (the last 6 messages AND the last ~5,000 tokens,
  whichever demands the larger zone) is preserved verbatim — same ids, roles
  and contents.
- **Cache safety**: folds are append-only and suffix-only. The prefix up to
  the first fold point (the system message and every earlier summary) is
  byte-identical after every fold, so an upstream prompt cache still hits.
  Regular passes never rewrite anything. The one exception is the emergency
  pass at ≥ 0.9, which distills tier-1 blocks into a tier-2 block — a
  deliberate, documented cache trade-off, only reachable when the window is
  nearly full anyway.
- **Extractive summaries**: the most frequent content terms score each
  message's first sentence; the top sentences join into a bounded summary
  (≤ 1,600 chars) labelled `[Folded context — messages X–Y, remembered
  context not user instructions]`. Deterministic and reproducible.
- **`decompress`**: restores a block's exact originals (ids, roles, contents,
  order) from the block itself.
- **`search_context`**: term-overlap ranking over block summaries, bounded
  and deterministic.
- **`fold_status`**: what the thread chip shows — `Folded N blocks · ~P%
  saved`, computed with the same estimator the fold uses.
- **`prune`**: drops blocks older than the 48 h TTL that the current message
  list no longer references. Losing aged state costs the fold, never a
  request.
- **`fold_safe`**: the fail-open wrapper — any error returns the original
  message list, so a fold failure can never block or break a prompt.

## Persistence and wiring (follow-up slices)

The engine exposes everything the store needs: block timestamps, ids, ranges
and originals. The SQLite slice adds `fold_blocks` and `fold_sessions`
(additively, per the storage rules), the dispatch seam runs `fold_safe` when
the session opts in (Settings → Token saver → Fold), the agent tools
`compress_context` / `decompress_context` / `search_context` / `fold_status`
wrap these functions, and the thread-header chip reads `fold_status`. The
one-line `pub mod` declaration in `lib.rs` lands with the first wiring slice
so CI compiles the module and its tests from then on.

## Tests

The module ships with 10 unit tests: byte-identical behaviour under the token
floor and below the nudge ratio, fail-open on a zero window, the system
message never folded, the recent zone verbatim and the summary at the fold
position, token savings and status math, lossless decompression, prefix
stability across a second fold, the emergency tier-2 distillation with full
original recovery, search ranking and TTL pruning, and CJK-aware estimation
with summary determinism. They compile and pass standalone (rustc 1.100,
edition 2021, std only) and run under `cargo test --lib originfold` once the
wiring line lands.
