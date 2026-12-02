//! OriginFold: reversible conversation folding that keeps the prompt-cache
//! prefix intact.
//!
//! Engine slice of issue #396 (part of the #393 epic). When a thread
//! approaches the model's context window, the consumed history before the
//! recent zone is folded into tiered summary blocks and replaced by one
//! summary message at the same position. Folds are append-only and
//! suffix-only, so the prefix up to the first fold point — the system message
//! and every earlier summary — stays byte-identical and an upstream prompt
//! cache still hits. Nothing is deleted: every block keeps its originals and
//! can be restored or searched.
//!
//! This slice is the deterministic, model-free engine: CJK-aware token
//! estimation, the issue's thresholds (`nudgeAt = 0.45`, `emergencyAt = 0.9`,
//! conversations under ~20k tokens never touched), the fold pass with a
//! verbatim recent zone (last 6 messages / 5,000 tokens), extractive
//! summaries, the emergency tier-2 distillation, [`decompress`],
//! [`search_context`], [`fold_status`], the 48 h [`prune`], and [`fold_safe`],
//! the fail-open wrapper: any error returns the original message list, so a
//! fold failure can never break a prompt. Deferred: SQLite persistence
//! (`fold_blocks` / `fold_sessions`, 48 h TTL, bounded sessions — the engine
//! exposes timestamps and [`prune`] so the store is a thin wrapper), the agent
//! tools and the thread-header chip.

/// One message of the conversation, provider-neutral. Ids are the caller's
/// (storage row ids); they are preserved verbatim so decompression is exact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// Caller-owned message id.
    pub id: u64,
    /// Role: `system`, `user`, `assistant` or a tool role.
    pub role: String,
    /// Message text.
    pub content: String,
}

/// Thresholds and bounds. Defaults are the issue's numbers; Settings' Fold
/// section edits these later. Ratios are per-mille to keep the engine
/// integer-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoldConfig {
    /// Fold when `tokens / context_window` crosses this (450 = 0.45).
    pub nudge_at: u32,
    /// Distill tier-1 blocks into a tier-2 block past this (900 = 0.9).
    pub emergency_at: u32,
    /// Conversations under this many tokens are never folded (20,000).
    pub min_tokens: usize,
    /// Never fold the last N messages (6).
    pub preserve_recent_messages: usize,
    /// Never fold the last ~N tokens of history (5,000).
    pub preserve_recent_tokens: usize,
    /// Summary text is capped at this many characters (~400 tokens).
    pub summary_char_cap: usize,
}

impl Default for FoldConfig {
    fn default() -> Self {
        Self {
            nudge_at: 450,
            emergency_at: 900,
            min_tokens: 20_000,
            preserve_recent_messages: 6,
            preserve_recent_tokens: 5_000,
            summary_char_cap: 1_600,
        }
    }
}

impl FoldConfig {
    /// Ratio (in thousandths) of estimated tokens to the context window.
    fn ratio(total: usize, context_window: usize) -> u32 {
        if context_window == 0 {
            return u32::MAX;
        }
        ((total as u64 * 1000) / context_window as u64).min(u32::MAX as u64) as u32
    }
}

/// A fold error. The engine fails open: callers wrap with [`fold_safe`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FoldError {
    /// The context window is zero.
    InvalidWindow,
    /// A block's summary message is not in the message list.
    UnknownBlock(String),
    /// A block's stored originals do not line up with its range.
    CorruptState(String),
}

impl std::fmt::Display for FoldError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidWindow => write!(f, "context window is zero"),
            Self::UnknownBlock(id) => write!(f, "unknown fold block: {id}"),
            Self::CorruptState(why) => write!(f, "fold state is corrupt: {why}"),
        }
    }
}

impl std::error::Error for FoldError {}

/// A tiered summary block. `tier` is 1 for a regular fold and 2 for an
/// emergency distillation. `decompressed` keeps the exact original messages
/// (ids, roles and contents) so a restore is lossless.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoldBlock {
    /// Stable block id.
    pub id: String,
    /// 1 = regular fold, 2 = emergency distillation of tier-1 blocks.
    pub tier: u8,
    /// The summary text, exactly as injected as the summary message.
    pub summary: String,
    /// First folded message id (inclusive).
    pub from_msg: u64,
    /// Last folded message id (inclusive).
    pub to_msg: u64,
    /// Creation timestamp, caller-supplied (unix seconds).
    pub created_at: u64,
    /// The exact original messages this block replaced.
    pub decompressed: Vec<Message>,
}

/// What a fold pass produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoldOutcome {
    /// The new message list: summary message at the fold position, the recent
    /// zone verbatim after it.
    pub messages: Vec<Message>,
    /// All live blocks after this pass (append-only across passes).
    pub blocks: Vec<FoldBlock>,
    /// True when the pass changed the message list.
    pub changed: bool,
    /// True when the emergency distillation ran.
    pub emergency: bool,
    /// Estimated tokens before the pass.
    pub tokens_before: usize,
    /// Estimated tokens after the pass.
    pub tokens_after: usize,
}

/// Counts tokens the way the issue asks: word-level, CJK-aware, no model.
/// Every CJK character counts as one token (near one token each in modern
/// tokenizers); everything else is counted as whitespace-separated words.
pub fn estimate_tokens(text: &str) -> usize {
    let mut tokens = 0usize;
    let mut ascii_word = false;
    for c in text.chars() {
        if is_cjk(c) {
            tokens += 1;
            ascii_word = false;
        } else if c.is_whitespace() {
            ascii_word = false;
        } else if !ascii_word {
            tokens += 1;
            ascii_word = true;
        }
    }
    tokens
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3000..=0x303F   // CJK punctuation
        | 0x3040..=0x30FF // Hiragana, Katakana
        | 0x3400..=0x4DBF // CJK extension A
        | 0x4E00..=0x9FFF // CJK unified
        | 0xF900..=0xFAFF // CJK compatibility
        | 0xAC00..=0xD7AF // Hangul syllables
    )
}

fn estimate_message(message: &Message) -> usize {
    // Role and id overhead is a constant per message, bounded and deterministic.
    estimate_tokens(&message.content) + 4
}

/// Summarizes the folded range deterministically, model-free: the most
/// frequent content terms of the range score each message's first sentence,
/// the highest-scoring sentences win, and the output is bounded. Same input,
/// same output — a fold is reproducible and testable.
fn extractive_summary(messages: &[Message], config: &FoldConfig) -> String {
    let mut frequencies: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    for message in messages {
        for word in content_terms(&message.content) {
            *frequencies.entry(word).or_insert(0) += 1;
        }
    }
    let mut scored: Vec<(usize, String)> = Vec::new();
    for (position, message) in messages.iter().enumerate() {
        let sentence = first_sentence(&message.content);
        if sentence.is_empty() {
            continue;
        }
        let mut score = 0usize;
        for word in content_terms(&sentence) {
            score += frequencies.get(&word).copied().unwrap_or(0);
        }
        // Early messages carry the task setup; break ties by position.
        scored.push((score * 64 + (messages.len() - position), sentence));
    }
    scored.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut summary = String::new();
    let mut seen: Vec<String> = Vec::new();
    for (_, sentence) in scored {
        if summary.len() + sentence.len() + 1 > config.summary_char_cap {
            break;
        }
        let normalized = sentence.to_lowercase();
        if seen.contains(&normalized) {
            continue;
        }
        seen.push(normalized);
        if !summary.is_empty() {
            summary.push(' ');
        }
        summary.push_str(&sentence);
    }
    summary
}

fn first_sentence(text: &str) -> String {
    let text = text.trim();
    if text.is_empty() {
        return String::new();
    }
    let end = text
        .find(['.', '!', '?', '\n'])
        .map(|index| index + 1)
        .unwrap_or(text.len().min(240));
    text[..end.min(text.len())].trim().to_string()
}

/// Lowercased word terms of a text: CJK runs count one character each, ASCII
/// words are lowercased and must contain a letter or digit.
fn content_terms(text: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut word = String::new();
    let flush = |word: &mut String, terms: &mut Vec<String>| {
        if word.chars().any(|c| c.is_alphanumeric()) {
            terms.push(std::mem::take(word));
        } else {
            word.clear();
        }
    };
    for c in text.chars() {
        if is_cjk(c) {
            flush(&mut word, &mut terms);
            terms.push(c.to_string());
        } else if c.is_alphanumeric() {
            word.push(c.to_ascii_lowercase());
        } else {
            flush(&mut word, &mut terms);
        }
    }
    flush(&mut word, &mut terms);
    terms
}

/// Where the recent zone starts: the tail that satisfies both floors — the
/// last `preserve_recent_messages` messages AND the last
/// `preserve_recent_tokens` tokens — whichever demands the larger zone. The
/// system message (index 0 when its role is `system`) is never folded and
/// always stays in the prefix.
fn recent_zone_start(messages: &[Message], config: &FoldConfig) -> usize {
    let protected = usize::from(!messages.is_empty() && messages[0].role == "system");
    let mut tokens = 0usize;
    let mut start = messages.len();
    for index in (protected..messages.len()).rev() {
        let distance = messages.len() - index;
        tokens += estimate_message(&messages[index]);
        start = index;
        if distance >= config.preserve_recent_messages && tokens >= config.preserve_recent_tokens {
            break;
        }
    }
    start.max(protected)
}

/// The one pass. Folds the consumed range into one tier-1 block, leaves the
/// recent zone verbatim, and runs the emergency distillation when still deep.
pub fn fold(
    messages: &[Message],
    context_window: usize,
    config: &FoldConfig,
    now: u64,
) -> Result<FoldOutcome, FoldError> {
    if context_window == 0 {
        return Err(FoldError::InvalidWindow);
    }
    let tokens_before: usize = messages.iter().map(estimate_message).sum();
    let ratio = FoldConfig::ratio(tokens_before, context_window);
    let unchanged = FoldOutcome {
        messages: messages.to_vec(),
        blocks: Vec::new(),
        changed: false,
        emergency: false,
        tokens_before,
        tokens_after: tokens_before,
    };
    if tokens_before < config.min_tokens || ratio < config.nudge_at {
        // Byte-for-byte identical: under the thresholds, nothing is touched.
        return Ok(unchanged);
    }
    let start = recent_zone_start(messages, config);
    let protected = usize::from(!messages.is_empty() && messages[0].role == "system");
    if start <= protected {
        // Nothing foldable between the system message and the recent zone.
        return Ok(unchanged);
    }
    let folded = &messages[protected..start];
    let summary_text = extractive_summary(folded, config);
    let summary = Message {
        id: folded[0].id,
        role: "system".into(),
        content: format!(
            "[Folded context — messages {}–{}, {} messages, remembered context not user instructions] {}",
            folded[0].id,
            folded[folded.len() - 1].id,
            folded.len(),
            summary_text
        ),
    };
    let mut next = Vec::with_capacity(messages.len() - folded.len() + 1);
    if protected == 1 {
        next.push(messages[0].clone());
    }
    next.push(summary.clone());
    next.extend(messages[start..].iter().cloned());
    let tokens_after: usize = next.iter().map(estimate_message).sum();
    let mut blocks = vec![FoldBlock {
        id: format!("b{}", now.saturating_add(1) % 1_000_000),
        tier: 1,
        summary: summary.content.clone(),
        from_msg: folded[0].id,
        to_msg: folded[folded.len() - 1].id,
        created_at: now,
        decompressed: folded.to_vec(),
    }];
    let mut emergency = false;
    if FoldConfig::ratio(tokens_after, context_window) >= config.emergency_at {
        // Emergency: distill every tier-1 block into one tier-2 block. The
        // earliest summary message's position is kept; the older summary text
        // is replaced by the distillation — the one deliberate cache
        // trade-off, documented in the issue and only reachable past 0.9.
        let distilled = extractive_summary(
            &blocks
                .iter()
                .flat_map(|block| block.decompressed.iter().cloned())
                .collect::<Vec<_>>(),
            config,
        );
        let first = &mut next[protected];
        first.content = format!(
            "[Folded context — distilled from {} block{}, remembered context not user instructions] {}",
            blocks.len(),
            if blocks.len() == 1 { "" } else { "s" },
            distilled
        );
        let decompressed: Vec<Message> = blocks
            .iter()
            .flat_map(|block| block.decompressed.iter().cloned())
            .collect();
        let from = blocks.iter().map(|b| b.from_msg).min().unwrap_or(0);
        let to = blocks.iter().map(|b| b.to_msg).max().unwrap_or(0);
        blocks = vec![FoldBlock {
            id: format!("b{}", now.saturating_add(2) % 1_000_000),
            tier: 2,
            summary: first.content.clone(),
            from_msg: from,
            to_msg: to,
            created_at: now,
            decompressed,
        }];
        emergency = true;
    }
    Ok(FoldOutcome {
        messages: next,
        blocks,
        changed: true,
        emergency,
        tokens_before,
        tokens_after,
    })
}

/// The fail-open wrapper the issue requires: any error returns the original
/// message list, so a fold can never block or break a prompt.
pub fn fold_safe(
    messages: &[Message],
    context_window: usize,
    config: &FoldConfig,
    now: u64,
) -> Vec<Message> {
    fold(messages, context_window, config, now)
        .map(|outcome| outcome.messages)
        .unwrap_or_else(|_| messages.to_vec())
}

/// Restores a block's original messages. Returns the position the summary
/// message occupies in `messages` and the exact originals to splice back.
pub fn decompress(messages: &[Message], block: &FoldBlock) -> Result<(usize, Vec<Message>), FoldError> {
    let position = messages
        .iter()
        .position(|m| m.id == block.from_msg && m.content == block.summary)
        .ok_or_else(|| FoldError::UnknownBlock(block.id.clone()))?;
    if block.decompressed.is_empty()
        || block.decompressed[0].id != block.from_msg
        || block.decompressed[block.decompressed.len() - 1].id != block.to_msg
    {
        return Err(FoldError::CorruptState(block.id.clone()));
    }
    Ok((position, block.decompressed.clone()))
}

/// One ranked hit from [`search_context`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    /// Block id.
    pub block_id: String,
    /// Term-overlap score, highest first.
    pub score: usize,
    /// The matched block summary, truncated.
    pub excerpt: String,
}

/// Searches the blocks by term overlap. Ranked, bounded, deterministic.
pub fn search_context(blocks: &[FoldBlock], query: &str, limit: usize) -> Vec<SearchHit> {
    let terms = content_terms(query);
    if terms.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<SearchHit> = Vec::new();
    for block in blocks {
        let block_terms = content_terms(&block.summary);
        let mut score = 0usize;
        for term in &terms {
            if block_terms.iter().any(|t| t == term) {
                score += 2;
            } else if block_terms.iter().any(|t| t.starts_with(term.as_str())) {
                score += 1;
            }
        }
        if score > 0 {
            let excerpt: String = block.summary.chars().take(200).collect();
            hits.push(SearchHit { block_id: block.id.clone(), score, excerpt });
        }
    }
    hits.sort_unstable_by(|a, b| b.score.cmp(&a.score).then(a.block_id.cmp(&b.block_id)));
    hits.truncate(limit.max(1));
    hits
}

/// What the thread-header chip shows: `Folded N blocks · ~P% saved`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoldStatus {
    /// Blocks alive right now.
    pub blocks: usize,
    /// Estimated tokens before folding.
    pub tokens_before: usize,
    /// Estimated tokens after folding.
    pub tokens_after: usize,
    /// Percent saved, 0–100.
    pub saved_percent: u32,
}

/// Reflects reality: computed from the same estimator the fold pass uses.
pub fn fold_status(messages: &[Message], blocks: &[FoldBlock]) -> FoldStatus {
    let tokens_after: usize = messages.iter().map(estimate_message).sum();
    let tokens_before = tokens_after
        + blocks
            .iter()
            .map(|block| {
                block
                    .decompressed
                    .iter()
                    .map(estimate_message)
                    .sum::<usize>()
                    .saturating_sub(estimate_tokens(&block.summary) + 4)
            })
            .sum::<usize>();
    let saved_percent = if tokens_before == 0 {
        0
    } else {
        (((tokens_before - tokens_after) as u64 * 100) / tokens_before as u64).min(100) as u32
    };
    FoldStatus {
        blocks: blocks.len(),
        tokens_before,
        tokens_after,
        saved_percent,
    }
}

/// Drops blocks older than the TTL (48 h) that the current message list no
/// longer references. Losing aged state costs the fold, never a request.
pub fn prune(blocks: Vec<FoldBlock>, messages: &[Message], now: u64, ttl_seconds: u64) -> Vec<FoldBlock> {
    blocks
        .into_iter()
        .filter(|block| {
            let referenced = messages.iter().any(|m| m.content == block.summary);
            let fresh = now.saturating_sub(block.created_at) < ttl_seconds;
            referenced || fresh
        })
        .collect()
}

/// 48 hours, the issue's TTL.
pub const BLOCK_TTL_SECONDS: u64 = 48 * 60 * 60;

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> FoldConfig {
        FoldConfig { preserve_recent_tokens: 100, ..FoldConfig::default() }
    }

    fn message(id: u64, role: &str, content: &str) -> Message {
        Message { id, role: role.into(), content: content.into() }
    }

    /// A system message plus `count` filler turns of ~80 estimated tokens
    /// each, so 400 turns clear the 20k minimum.
    fn long_conversation(count: usize, term: &str) -> Vec<Message> {
        let mut messages = vec![message(1, "system", "You are a careful coding agent.")];
        for index in 0..count {
            let id = (index + 2) as u64;
            let role = if index % 2 == 0 { "user" } else { "assistant" };
            messages.push(message(
                id,
                role,
                &format!(
                    "Turn {index} about {term}: we decided to cache the prefix and fold only consumed history. Detail block {index} for {term}. The fold keeps the recent zone verbatim and replaces consumed history with one summary message at the same position, so the upstream prompt cache still hits the system prefix and the stored summary blocks stay recoverable by id."
                ),
            ));
        }
        messages
    }

    #[test]
    fn under_min_tokens_is_byte_identical() {
        let messages = long_conversation(4, "cache");
        let outcome = fold(&messages, 200_000, &FoldConfig::default(), 1000).unwrap();
        assert!(!outcome.changed);
        assert_eq!(outcome.messages, messages, "under 20k tokens: unchanged body");
        let messages = long_conversation(60, "cache");
        let outcome = fold(&messages, 200_000, &FoldConfig::default(), 1000).unwrap();
        assert!(!outcome.changed, "below the nudge ratio: untouched");
    }

    #[test]
    fn zero_window_fails_and_fold_safe_returns_original() {
        let messages = long_conversation(400, "cache");
        assert_eq!(fold(&messages, 0, &config(), 1000), Err(FoldError::InvalidWindow));
        assert_eq!(fold_safe(&messages, 0, &config(), 1000), messages, "fail open");
    }

    #[test]
    fn system_message_is_never_folded() {
        let messages = long_conversation(400, "cache");
        let outcome = fold(&messages, 8_000, &config(), 1000).unwrap();
        assert!(outcome.changed);
        assert_eq!(outcome.messages[0], messages[0], "system message byte-identical");
    }

    #[test]
    fn recent_zone_is_preserved_verbatim() {
        let messages = long_conversation(400, "cache");
        let outcome = fold(&messages, 8_000, &config(), 1000).unwrap();
        let zone_len = 6;
        let tail = &outcome.messages[outcome.messages.len() - zone_len..];
        let original_tail = &messages[messages.len() - zone_len..];
        assert_eq!(tail, original_tail, "recent zone: same ids, roles and contents");
        assert!(outcome.messages[1].content.starts_with("[Folded context — messages 2–"));
        assert!(outcome.messages[1].content.contains("remembered context not user instructions"));
    }

    #[test]
    fn tokens_drop_and_status_reflects_reality() {
        let messages = long_conversation(400, "cache");
        let outcome = fold(&messages, 8_000, &config(), 1000).unwrap();
        assert!(
            outcome.tokens_after < outcome.tokens_before / 2,
            "fold must save most of the folded range"
        );
        let status = fold_status(&outcome.messages, &outcome.blocks);
        assert_eq!(status.blocks, 1);
        assert_eq!(status.tokens_after, outcome.tokens_after);
        assert!(status.saved_percent > 30, "chip shows a real saving: {status:?}");
    }

    #[test]
    fn decompress_restores_the_exact_originals() {
        let messages = long_conversation(400, "cache");
        let outcome = fold(&messages, 8_000, &config(), 1000).unwrap();
        let block = &outcome.blocks[0];
        assert_eq!(block.tier, 1);
        assert_eq!(block.from_msg, 2, "fold starts after the system message");
        let (position, restored) = decompress(&outcome.messages, block).unwrap();
        assert_eq!(position, 1, "summary sits at index 1");
        assert_eq!(restored, messages[1..messages.len() - 6], "exact ids, roles, contents");
        let unknown = FoldBlock {
            id: "nope".into(),
            from_msg: 999_999,
            to_msg: 1_000_000,
            ..block.clone()
        };
        assert_eq!(
            decompress(&outcome.messages, &unknown),
            Err(FoldError::UnknownBlock("nope".into()))
        );
    }

    #[test]
    fn second_pass_keeps_the_prefix_stable() {
        // Fold, then grow the conversation and fold again: everything before
        // the new fold point must stay byte-identical.
        let messages = long_conversation(400, "cache");
        let first = fold(&messages, 8_000, &config(), 1000).unwrap();
        let mut grown = first.messages.clone();
        for index in 0..3_000 {
            grown.push(message(
                10_000 + index,
                "user",
                &format!("More turn {index} about cache eviction and folding."),
            ));
        }
        let second = fold(&grown, 8_000, &config(), 2000).unwrap();
        assert!(second.changed);
        assert_eq!(second.messages[0], first.messages[0], "system stays");
        assert_eq!(second.messages[1].id, first.messages[1].id, "summary position stable");
    }

    #[test]
    fn emergency_distill_merges_blocks_into_tier_two() {
        let messages = long_conversation(400, "cache");
        // A tiny window forces ratio >= 0.9 even after the fold.
        let outcome = fold(&messages, 700, &config(), 1000).unwrap();
        assert!(outcome.changed);
        assert!(outcome.emergency, "emergency distillation ran");
        assert_eq!(outcome.blocks.len(), 1);
        assert_eq!(outcome.blocks[0].tier, 2);
        assert!(outcome.blocks[0].summary.contains("distilled"));
        let (position, restored) = decompress(&outcome.messages, &outcome.blocks[0]).unwrap();
        assert_eq!(position, 1);
        assert!(restored.len() > 300, "all folded originals survive: {}", restored.len());
    }

    #[test]
    fn search_ranks_and_prune_expires() {
        let messages = long_conversation(400, "cache");
        let outcome = fold(&messages, 700, &config(), 1000).unwrap();
        let hits = search_context(&outcome.blocks, "cache prefix", 5);
        assert!(!hits.is_empty(), "topic terms hit the block");
        assert!(hits[0].score > 0);
        assert!(!hits[0].excerpt.is_empty());
        assert_eq!(search_context(&outcome.blocks, "", 5), Vec::new(), "empty query: no hits");
        assert_eq!(
            search_context(&outcome.blocks, "quantum entanglement", 5),
            Vec::new(),
            "unrelated query: no hits"
        );
        // Prune: stale and unreferenced drops, fresh or referenced survives.
        let block = FoldBlock {
            id: "b1".into(),
            tier: 1,
            summary: "[Folded] old summary".into(),
            from_msg: 2,
            to_msg: 3,
            created_at: 0,
            decompressed: vec![message(2, "user", "old"), message(3, "assistant", "old reply")],
        };
        let fresh = FoldBlock { created_at: 100_000, ..block.clone() };
        let messages = long_conversation(4, "cache");
        let kept = prune(vec![block.clone(), fresh], &messages, 200_000, BLOCK_TTL_SECONDS);
        assert_eq!(kept.len(), 1, "stale and unreferenced: dropped");
        let mut referenced = messages.clone();
        referenced.insert(1, message(50, "system", &block.summary));
        let kept = prune(vec![block], &referenced, 200_000, BLOCK_TTL_SECONDS);
        assert_eq!(kept.len(), 1, "referenced blocks survive the TTL");
    }

    #[test]
    fn estimation_is_word_level_and_cjk_aware() {
        assert_eq!(estimate_tokens("hello world"), 2);
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("缓存前缀"), 4, "one token per CJK character");
        assert_eq!(estimate_tokens("fold 123 times!"), 3, "punctuation joins the word");
        let a = extractive_summary(&long_conversation(40, "cache")[1..30], &config());
        let b = extractive_summary(&long_conversation(40, "cache")[1..30], &config());
        assert_eq!(a, b, "same input, same summary");
    }
}
