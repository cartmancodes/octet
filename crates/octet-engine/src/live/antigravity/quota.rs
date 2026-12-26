//! Antigravity's quota refusal. Once an account's quota has run out, `agy`
//! (1.5.21, seen on 2026-12-24) answers a prompt with one line of text,
//! `⚠ Individual quota reached. … Resets in …`, sent as an ordinary
//! `agent_message_chunk`, and ends the turn with an ordinary `end_turn`. Its
//! own log calls it `RESOURCE_EXHAUSTED (code 429)`, but nothing on the wire
//! marks it: no error, no other stop reason, no field. So the text is all
//! Octet can go by, and the rule is kept narrow: a reply that only mentions
//! a quota, says more, or comes with a tool call is an answer.

/// The most bytes of a turn's reply kept: past it, the reply is no refusal.
const KEPT: usize = 1024;
/// The most bytes a refusal holds, trimmed.
const REFUSAL_MOST: usize = 300;

/// What the running turn has said, as far as telling a refusal needs.
#[derive(Default)]
pub(super) struct Reply {
    /// The reply's text so far, while it is no longer than [`KEPT`].
    text: String,
    /// The reply has outgrown [`KEPT`].
    long: bool,
    /// The turn has made a tool call.
    tool: bool,
}

impl Reply {
    /// The reply goes on with `chunk`.
    pub(super) fn text(&mut self, chunk: &str) {
        if self.long || self.text.len() + chunk.len() > KEPT {
            self.long = true;
            self.text.clear();
        } else {
            self.text.push_str(chunk);
        }
    }

    /// The turn made a tool call.
    pub(super) fn tool(&mut self) {
        self.tool = true;
    }

    /// The turn's refusal, trimmed, if the whole turn was one; the reply is
    /// forgotten.
    pub(super) fn take_refusal(&mut self) -> Option<String> {
        let reply = std::mem::take(self);
        (!reply.long && !reply.tool && is_quota_refusal(&reply.text))
            .then(|| reply.text.trim().to_owned())
    }
}

/// Whether `reply`, a turn's whole text, is Antigravity's quota refusal: one
/// short paragraph (at most 300 bytes trimmed, no blank line) that starts
/// with `⚠` and says `quota reached` (case ignored).
pub(super) fn is_quota_refusal(reply: &str) -> bool {
    let reply = reply.trim();
    reply.len() <= REFUSAL_MOST
        && reply.starts_with('⚠')
        && !reply.lines().any(|line| line.trim().is_empty())
        && reply.to_lowercase().contains("quota reached")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `agy` 1.5.21 replied on 2026-12-24, exactly.
    const SEEN: &str = octet_testkit::scenario::AGY_QUOTA_REPLY;

    #[test]
    fn the_refusal_seen_is_one() {
        assert!(is_quota_refusal(SEEN));
        assert!(is_quota_refusal("⚠ QUOTA REACHED"));
        assert!(is_quota_refusal(
            "⚠ Individual quota reached.\nResets in 1h."
        ));
    }

    #[test]
    fn near_misses_are_answers() {
        // Mentions a quota, without the warning sign or the words.
        assert!(!is_quota_refusal("Your quota reached its limit."));
        assert!(!is_quota_refusal("⚠ Your quota is nearly used up."));
        assert!(!is_quota_refusal("The ⚠ Individual quota reached notice."));
        // More than one paragraph.
        assert!(!is_quota_refusal(
            "⚠ Individual quota reached.\n\nHere is the answer anyway."
        ));
        // Too long: 301 bytes.
        let long = format!(
            "⚠ quota reached{}",
            "x".repeat(301 - "⚠ quota reached".len())
        );
        assert_eq!(long.len(), 301);
        assert!(!is_quota_refusal(&long));
        let most = &long[..300];
        assert!(is_quota_refusal(most));
        assert!(!is_quota_refusal(""));
    }

    #[test]
    fn a_turn_is_a_refusal_only_when_it_says_nothing_else() {
        let mut reply = Reply::default();
        for chunk in SEEN.split_inclusive(' ') {
            reply.text(chunk);
        }
        assert_eq!(reply.take_refusal().as_deref(), Some(SEEN.trim()));
        // Taken: the next turn starts afresh.
        assert_eq!(reply.take_refusal(), None);

        let mut reply = Reply::default();
        reply.tool();
        reply.text(SEEN);
        assert_eq!(reply.take_refusal(), None);

        // A second paragraph, in a later chunk.
        let mut reply = Reply::default();
        reply.text(SEEN);
        reply.text("\nAnd here is the answer anyway.");
        assert_eq!(reply.take_refusal(), None);

        // Whitespace past what is kept still makes the reply too long.
        let mut reply = Reply::default();
        reply.text(SEEN);
        reply.text(&" ".repeat(KEPT));
        reply.text("\n");
        assert_eq!(reply.take_refusal(), None);
    }
}
