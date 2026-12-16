//! Defines worker review policy, deterministic prompts and request identity.

use harn_protocol::{
    DriverKind, PermissionModeOption, WorkerTaskSpec, WorkerWakeItem, WorkerWakeMode,
};

/// Restricts dispatch to root conversations in the first release.
pub(super) const MAX_DISPATCH_DEPTH: u8 = 1;
/// Bounds parallel launches and the size of a batch projection.
pub(crate) const MAX_WORKERS_PER_BATCH: usize = 8;
/// Keeps eight full briefs well below the frame limit even after JSON escaping.
pub(super) const MAX_BRIEF_BYTES: usize = 64 * 1024;
/// Bounds child titles and parent history previews.
const MAX_BRIEF_PREVIEW_BYTES: usize = 256;
/// Caps the list of review hints attached to one brief.
pub(super) const MAX_PATHS_PER_TASK: usize = 64;
/// Bounds each workspace-relative hint in a canonical brief.
pub(super) const MAX_PATH_BYTES: usize = 4096;
/// Limits the answer retained in each batch projection.
pub(in crate::runtime) const MAX_RESULT_SUMMARY_BYTES: usize = 16 * 1024;
/// Shares a single context budget across all results merged into one wake.
const MAX_WAKE_PROMPT_BYTES: usize = 64 * 1024;

/// Describes the actual review protections of the selected runtime.
pub(super) fn protection_note(kind: DriverKind) -> &'static str {
    match kind {
        DriverKind::Codex => "Sandboxed read-only (prompts on escalation)",
        DriverKind::Qwen => "Blocks writes & shell (subject to saved Qwen rules)",
        DriverKind::Agy => "Prompts before edits & commands",
        DriverKind::Cursor => "Advisory read-only (no runtime shell block)",
        _ => unreachable!("each registered driver has a review policy"),
    }
}

/// Resolves a native review mode using the account's advertised capabilities.
pub(super) fn review_mode(kind: DriverKind, modes: &[PermissionModeOption]) -> Option<String> {
    Some(
        match kind {
            DriverKind::Codex => "read-only",
            DriverKind::Qwen if modes.iter().any(|m| m.id == "dontAsk") => "dontAsk",
            DriverKind::Qwen | DriverKind::Agy => "default",
            DriverKind::Cursor => "plan",
            _ => unreachable!("each registered driver has a review policy"),
        }
        .to_owned(),
    )
}

/// Returns the longest whole-character prefix within the byte limit and flags loss.
pub(in crate::runtime) fn truncate_utf8(text: &str, max_bytes: usize) -> (String, bool) {
    (
        text[..text.floor_char_boundary(max_bytes)].to_owned(),
        text.len() > max_bytes,
    )
}

/// Normalizes whitespace before clipping the preview.
pub(super) fn brief_preview(brief: &str) -> String {
    truncate_utf8(
        &brief.split_whitespace().collect::<Vec<_>>().join(" "),
        MAX_BRIEF_PREVIEW_BYTES,
    )
    .0
}

/// Renders review instructions without relying on a driver's native enforcement.
pub(in crate::runtime) fn build_worker_brief_prompt(
    brief: &str,
    paths: &[String],
    readonly_hint: bool,
) -> String {
    let mut text = String::new();
    if readonly_hint {
        text.push_str("Review only. Do not modify files or repository state.\n\n");
    }
    text.push_str(brief);
    if !paths.is_empty() {
        text.push_str("\n\nRelevant workspace paths\n- ");
        text.push_str(&paths.join("\n- "));
    }
    text
}

/// Identifies the following JSON as worker output to evaluate.
const WAKE_HEADER: &str = "Review these worker results and summarize the findings for the user.\n";

/// Keeps at least one escaped scalar available per summary when metadata fills the prompt.
const MIN_SUMMARY_BYTES: usize = 6;

/// Shares the escaped JSON budget among runs before recording the canonical event.
pub(in crate::runtime) fn bound_wake_items(runs: &mut Vec<WorkerWakeItem>) {
    // Extremely large backlogs leave the tail pending for the next turn.
    let mut remaining = MAX_WAKE_PROMPT_BYTES - WAKE_HEADER.len() - 2;
    let mut summaries = Vec::new();
    for run in runs.iter_mut() {
        let summary = std::mem::take(&mut run.summary);
        let overhead = serde_json::to_vec(run)
            .expect("wake items contain only JSON values")
            .len()
            + 1;
        if overhead + (summaries.len() + 1) * MIN_SUMMARY_BYTES > remaining {
            break;
        }
        remaining -= overhead;
        summaries.push(summary);
    }
    runs.truncate(summaries.len());
    let count = runs.len();
    for (i, (run, mut summary)) in runs.iter_mut().zip(summaries).enumerate() {
        let budget = remaining / (count - i);
        let mut used = 0;
        for (offset, ch) in summary.char_indices() {
            let bytes = match ch {
                '"' | '\\' | '\n' | '\r' | '\t' | '\u{08}' | '\u{0c}' => 2,
                '\0'..='\u{1f}' => 6,
                _ => ch.len_utf8(),
            };
            if used + bytes > budget {
                summary.truncate(offset);
                break;
            }
            used += bytes;
        }
        run.summary = summary;
        remaining -= used;
    }
}

/// Renders the same ordered results carried by the wake event.
pub(in crate::runtime) fn build_worker_wake_prompt(runs: &[WorkerWakeItem]) -> String {
    let mut text = String::from(WAKE_HEADER);
    text.push_str(&serde_json::to_string(runs).expect("wake items contain only JSON values"));
    text.truncate(text.floor_char_boundary(MAX_WAKE_PROMPT_BYTES));
    text
}

/// Hashes a fixed-order tuple of typed, map-free fields independent of JSON request spelling.
pub(super) fn compute_dispatch_request_hash(
    wake_mode: WorkerWakeMode,
    tasks: &[WorkerTaskSpec],
) -> String {
    sha256(serde_json::to_vec(&(wake_mode, tasks)).expect("worker tasks contain only JSON values"))
}

// FIPS 180-4, specialized for the owned canonical request buffer.
fn sha256(mut input: Vec<u8>) -> String {
    use std::fmt::Write as _;
    let bits = u64::try_from(input.len()).expect("RPC frames fit in u64") * 8;
    input.push(0x80);
    input.resize((input.len() + 8).next_multiple_of(64) - 8, 0);
    input.extend_from_slice(&bits.to_be_bytes());
    let mut state = SHA256_H0;
    for block in input.as_chunks::<64>().0 {
        compress(&mut state, block);
    }
    let mut out = String::new();
    for word in state {
        write!(out, "{word:08x}").expect("String formatting is infallible");
    }
    out
}
#[expect(
    clippy::many_single_char_names,
    reason = "Matches FIPS 180-4 SHA-256 working variables a..=h"
)]
fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut schedule = [0u32; 64];
    for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
        schedule[i] = u32::from_be_bytes(*chunk);
    }
    for i in 16..64 {
        let s0 = schedule[i - 15].rotate_right(7)
            ^ schedule[i - 15].rotate_right(18)
            ^ (schedule[i - 15] >> 3);
        let s1 = schedule[i - 2].rotate_right(17)
            ^ schedule[i - 2].rotate_right(19)
            ^ (schedule[i - 2] >> 10);
        schedule[i] = schedule[i - 16]
            .wrapping_add(s0)
            .wrapping_add(schedule[i - 7])
            .wrapping_add(s1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let temp1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(SHA256_K[i])
            .wrapping_add(schedule[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let temp2 = s0.wrapping_add(maj);

        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(temp1);
        d = c;
        c = b;
        b = a;
        a = temp1.wrapping_add(temp2);
    }

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
    state[5] = state[5].wrapping_add(f);
    state[6] = state[6].wrapping_add(g);
    state[7] = state[7].wrapping_add(h);
}
/// SHA-256 round constants defined in FIPS 180-4 §4.2.2.
const SHA256_K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

/// SHA-256 initial hash values defined in FIPS 180-4 §5.3.3.
const SHA256_H0: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

#[cfg(test)]
mod tests {
    //! Checks byte budgets and the request digest independently of the store.
    use super::*;
    #[test]
    fn sha256_matches_fips_vectors() {
        assert_eq!(
            sha256(b"abc".to_vec()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq".to_vec()),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }
    #[test]
    fn bounded_wake_retains_every_ordinal_and_matches_canonical_results() {
        let mut runs: Vec<_> = (0..MAX_WORKERS_PER_BATCH)
            .map(|i| WorkerWakeItem {
                batch_id: crate::ids::next_worker_batch_id(),
                run_id: crate::ids::next_worker_run_id(),
                child_turn_id: crate::ids::next_turn_id(),
                worker_thread_id: Some(crate::ids::next_thread_id()),
                outcome_kind: harn_protocol::WorkerOutcomeKind::Completed,
                summary: format!("{i}{}", "界\n\0".repeat(MAX_RESULT_SUMMARY_BYTES)),
            })
            .collect();
        bound_wake_items(&mut runs);
        assert_eq!(runs.len(), MAX_WORKERS_PER_BATCH);
        let prompt = build_worker_wake_prompt(&runs);
        assert!(prompt.len() <= MAX_WAKE_PROMPT_BYTES);
        assert_eq!(
            serde_json::from_str::<Vec<WorkerWakeItem>>(&prompt[WAKE_HEADER.len()..]).unwrap(),
            runs
        );
        assert!(
            serde_json::to_vec(&harn_protocol::EventPayload::WorkerWake(
                harn_protocol::WorkerWakeEvent { runs }
            ))
            .unwrap()
            .len()
                <= MAX_WAKE_PROMPT_BYTES
        );
    }

    #[test]
    fn preserves_utf8_boundaries() {
        assert_eq!(truncate_utf8("a界", 3), ("a".into(), true));
        assert_eq!(brief_preview("  a\n b  "), "a b");
    }

    #[test]
    fn selects_expected_review_permission_modes_per_driver() {
        let qwen_modes = [PermissionModeOption {
            id: "dontAsk".into(),
            label: "Don't Ask".into(),
            description: None,
            is_read_only_hint: None,
        }];
        assert_eq!(
            review_mode(DriverKind::Codex, &[]).as_deref(),
            Some("read-only")
        );
        assert_eq!(
            review_mode(DriverKind::Qwen, &qwen_modes).as_deref(),
            Some("dontAsk")
        );
        assert_eq!(
            review_mode(DriverKind::Qwen, &[]).as_deref(),
            Some("default")
        );
        assert_eq!(
            review_mode(DriverKind::Agy, &[]).as_deref(),
            Some("default")
        );
        assert_eq!(
            review_mode(DriverKind::Cursor, &[]).as_deref(),
            Some("plan")
        );
    }
}
