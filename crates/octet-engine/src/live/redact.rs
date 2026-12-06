//! Key mode's mask: the key in anything a session says is replaced by its
//! redacted form (`sk-ant-usr…abcd`). Commands Claude runs inherit its
//! environment, so a tool's output, a hook's or Claude's own reply can hold
//! the key; the session passes everything it emits through one
//! [`Redactor`], so the key reaches no journal, hub or phone.
use super::{
    ApprovalSummary, CUT_MARK, Event, HookOutcome, ModelInfo, Outcome, SkillInfo, ToolCall,
};
use crate::auth::Secret;
use std::path::PathBuf;

/// The shortest start of the key, cut off by a text's end, that is masked:
/// shorter ones show at most one character the redacted form hides.
const CUT_SHOWN: usize = 12;
/// The shortest end of the key, its start cut off just before it, that is
/// masked: the redacted form shows the last four characters, so shorter
/// ones show at most one it hides.
const CUT_TAIL_SHOWN: usize = 6;

/// Masks one key in a session's output. Streamed text may split the key
/// across deltas, so the end of the text seen so far that could begin the
/// key is held back until the next delta, or until any other event comes.
pub(crate) struct Redactor {
    /// The key to hide.
    key: Secret,
    /// What shows in its place.
    redacted: String,
    /// Streamed text held back: a proper prefix of the key, at most.
    pending: String,
}

impl Redactor {
    /// A mask for `secret`.
    pub(crate) fn new(secret: &Secret) -> Self {
        Self {
            key: secret.clone(),
            redacted: secret.redacted(),
            pending: String::new(),
        }
    }

    /// The streamed `chunk` with the key masked, less any end that could be
    /// the key's start, which is held back for the next chunk or [`flush`].
    ///
    /// [`flush`]: Redactor::flush
    pub(crate) fn text(&mut self, chunk: String) -> String {
        let mut text = if self.pending.is_empty() {
            chunk
        } else {
            std::mem::take(&mut self.pending) + &chunk
        };
        if text.contains(self.key.expose()) {
            text = self.whole(&text);
        }
        let held = self.held_back(&text);
        self.pending = text.split_off(text.len() - held);
        // What is released did not go on as the key: a long start of it in
        // there comes out as the redacted form, as `flush` would give it.
        self.starts(&text)
    }

    /// The text held back, released: it was not the key, or the text ended
    /// inside it. A start long enough to show what the redacted form hides
    /// comes out as the redacted form.
    pub(crate) fn flush(&mut self) -> String {
        let held = std::mem::take(&mut self.pending);
        if held.len() >= CUT_SHOWN {
            self.redacted.clone()
        } else {
            held
        }
    }

    /// `text` with every whole occurrence of the key masked, every start of
    /// it (at least [`CUT_SHOWN`] characters, anywhere: a cut, or text that
    /// went on otherwise, ended it), and the end of one whose start a cut
    /// dropped (at least [`CUT_TAIL_SHOWN`] characters just after
    /// [`CUT_MARK`]).
    pub(crate) fn line(&self, text: &str) -> String {
        let mut text = self.whole(text);
        let cuts: Vec<usize> = text.match_indices(CUT_MARK).map(|(at, _)| at).collect();
        // From the last, so the earlier positions still hold.
        for at in cuts.into_iter().rev() {
            let after = at + CUT_MARK.len();
            let end = self.cut_tail(&text[after..]);
            if end >= CUT_TAIL_SHOWN {
                text.replace_range(after..after + end, &self.redacted);
            }
        }
        self.starts(&text)
    }

    /// `text` with every start of the key at least [`CUT_SHOWN`] characters
    /// long, as much of it as matches, replaced by the redacted form.
    fn starts(&self, text: &str) -> String {
        let key = self.key.expose();
        let lead = &key[..CUT_SHOWN];
        if !text.contains(lead) {
            return text.to_owned();
        }
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(at) = rest.find(lead) {
            out.push_str(&rest[..at]);
            let tail = &rest[at..];
            let len = tail
                .bytes()
                .zip(key.bytes())
                .take_while(|(a, b)| a == b)
                .count();
            // Back to a character boundary of both.
            let len = (CUT_SHOWN..=len)
                .rev()
                .find(|&len| tail.is_char_boundary(len))
                .unwrap_or(CUT_SHOWN);
            out.push_str(&self.redacted);
            rest = &tail[len..];
        }
        out.push_str(rest);
        out
    }

    /// The length of the longest start of `text` that is a proper end of
    /// the key: what may be the key's end, its start cut off before it.
    fn cut_tail(&self, text: &str) -> usize {
        let key = self.key.expose();
        (1..key.len().min(text.len() + 1))
            .rev()
            .find(|&len| {
                let from = key.len() - len;
                key.is_char_boundary(from) && text.starts_with(&key[from..])
            })
            .unwrap_or(0)
    }

    /// `text` with every whole occurrence of the key masked.
    fn whole(&self, text: &str) -> String {
        text.replace(self.key.expose(), &self.redacted)
    }

    /// `event` with the key masked in each of its texts, after any streamed
    /// text held back (as its own [`Event::Text`]) when `event` is not text.
    pub(crate) fn event(&mut self, event: Event) -> Vec<Event> {
        if let Event::Text(chunk) = event {
            let text = self.text(chunk);
            return if text.is_empty() {
                Vec::new()
            } else {
                vec![Event::Text(text)]
            };
        }
        let held = self.flush();
        let masked = self.masked(event);
        if held.is_empty() {
            vec![masked]
        } else {
            vec![Event::Text(held), masked]
        }
    }

    /// The length of the longest end of `text` that is a proper prefix of
    /// the key: what may be the key's start, cut off by the chunk's end.
    fn held_back(&self, text: &str) -> usize {
        let key = self.key.expose();
        (1..key.len().min(text.len() + 1))
            .rev()
            .find(|&len| key.is_char_boundary(len) && text.ends_with(&key[..len]))
            .unwrap_or(0)
    }

    /// [`Redactor::line`] for an owned text, which it keeps when nothing in
    /// it could be the key or its cut start.
    fn string(&self, text: String) -> String {
        let key = self.key.expose();
        if text.contains(&key[..CUT_SHOWN]) || text.contains(&key[key.len() - CUT_TAIL_SHOWN..]) {
            self.line(&text)
        } else {
            text
        }
    }

    fn strings(&self, texts: Vec<String>) -> Vec<String> {
        texts.into_iter().map(|text| self.string(text)).collect()
    }

    /// `event` with every text in it masked, streamed text included (whole,
    /// with nothing held back). Every variant is listed, so a new one with
    /// text cannot pass unmasked.
    fn masked(&self, event: Event) -> Event {
        let s = |text: String| self.string(text);
        match event {
            Event::Ready { session } => Event::Ready {
                session: s(session),
            },
            Event::Models(models) => Event::Models(
                models
                    .into_iter()
                    .map(|model| ModelInfo {
                        selection: s(model.selection),
                        id: model.id.map(s),
                        name: s(model.name),
                        description: s(model.description),
                    })
                    .collect(),
            ),
            Event::ModelSelected(model) => Event::ModelSelected(s(model)),
            Event::Effort(effort) => Event::Effort(effort.map(s)),
            Event::User(text) => Event::User(s(text)),
            Event::Text(text) => Event::Text(s(text)),
            Event::Tool(call) => Event::Tool(ToolCall {
                id: s(call.id),
                name: s(call.name),
                target: s(call.target),
                phase: call.phase,
                detail: s(call.detail),
            }),
            Event::Approval {
                id,
                detail,
                summary,
            } => Event::Approval {
                id,
                detail: s(detail),
                summary: ApprovalSummary {
                    action: s(summary.action),
                    command: summary.command.map(s),
                    files: self.strings(summary.files),
                    cwd: summary.cwd.map(s),
                    scope: s(summary.scope),
                },
            },
            Event::Usage(usage) => Event::Usage(s(usage)),
            Event::Finished { outcome } => Event::Finished {
                outcome: match outcome {
                    Outcome::Other(status) => Outcome::Other(s(status)),
                    outcome @ (Outcome::Completed | Outcome::Interrupted | Outcome::Failed) => {
                        outcome
                    }
                },
            },
            Event::Skills(skills) => Event::Skills(
                skills
                    .into_iter()
                    .map(|skill| SkillInfo {
                        name: s(skill.name),
                        description: s(skill.description),
                        aliases: self.strings(skill.aliases),
                        argument_hint: s(skill.argument_hint),
                        path: skill.path.map(|path| self.path(path)),
                    })
                    .collect(),
            ),
            Event::Hook {
                name,
                event,
                outcome,
                detail,
            } => Event::Hook {
                name: s(name),
                event: s(event),
                outcome: match outcome {
                    HookOutcome::Decided(decision) => HookOutcome::Decided(s(decision)),
                    outcome @ (HookOutcome::Ran | HookOutcome::Failed | HookOutcome::Blocked) => {
                        outcome
                    }
                },
                detail: s(detail),
            },
            Event::Notice(notice) => Event::Notice(s(notice)),
            Event::Error(error) => Event::Error(s(error)),
            event @ (Event::ModeChanged(_)
            | Event::Started
            | Event::ApprovalClosed(_)
            | Event::Background(_)
            | Event::Stopped) => event,
        }
    }

    /// A path with the key masked, when it is text.
    fn path(&self, path: PathBuf) -> PathBuf {
        match path.into_os_string().into_string() {
            Ok(text) => PathBuf::from(self.string(text)),
            Err(raw) => PathBuf::from(raw),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::ToolPhase;

    const KEY: &str = "sk-ant-usr-0123456789abcdefghijklmnopqrstuvwxyz";
    const SHOWN: &str = "sk-ant-usr…wxyz";

    fn mask() -> Redactor {
        Redactor::new(&crate::auth::check_key(KEY).unwrap())
    }

    /// Whether `text` holds any 8 characters of the key's hidden part.
    fn leaks(text: &str) -> bool {
        let hidden = &KEY[10..];
        (0..=hidden.len() - 8).any(|start| text.contains(&hidden[start..start + 8]))
    }

    /// The text of `events`, joined.
    fn joined(events: &[Event]) -> String {
        events
            .iter()
            .map(|event| match event {
                Event::Text(text) => text.as_str(),
                _ => "",
            })
            .collect()
    }

    #[test]
    fn a_key_cut_by_the_preview_limit_is_masked() {
        use crate::live::{EVENT_BYTES, limited};
        let mut redactor = mask();
        for kept in 1..KEY.len() {
            // The real cut: `kept` characters of the key before it.
            let cut = limited(&format!("{}{KEY} after", "a".repeat(EVENT_BYTES - kept)));
            assert!(cut.ends_with("[detail exceeds preview limit]"));
            let shown = redactor.line(&cut);
            assert!(
                !leaks(&shown),
                "{kept} kept: {}",
                &shown[shown.len() - 80..]
            );
            assert!(shown.ends_with("[detail exceeds preview limit]"));
            // Inside a longer message, as the mode refusal shows it, and as
            // an event's field.
            let shown = redactor.line(&format!("Mode change refused by Claude: {cut}"));
            assert!(!leaks(&shown), "{kept} kept");
            let shown = format!("{:?}", redactor.event(Event::Error(cut)));
            assert!(!leaks(&shown), "{kept} kept");
        }
        // A key cut by the text's own end.
        assert_eq!(
            redactor.line(&format!("x {}", &KEY[..30])),
            format!("x {SHOWN}")
        );
        // A start too short to show anything hidden stays.
        assert_eq!(redactor.line("x sk-ant-usr-"), "x sk-ant-usr-");
    }

    #[test]
    fn a_key_cut_by_short_is_masked() {
        use crate::live::short;
        let redactor = mask();
        for kept in 1..KEY.len() {
            // `short`'s real cut: `kept` characters of the key before its mark.
            let cut = short(&format!("{}{KEY} after", "a".repeat(256 - kept)));
            assert!(
                cut.ends_with(&format!("{}{CUT_MARK}", &KEY[..kept])),
                "{kept}"
            );
            let shown = redactor.line(&format!("Claude reports: {cut} (status)"));
            assert!(!leaks(&shown), "{kept} kept");
            if kept >= CUT_SHOWN {
                assert!(
                    shown.contains(&format!("{SHOWN}{CUT_MARK} (status)")),
                    "{shown}"
                );
            }
            // As an event's field, which goes through the same check.
            let mut redactor = mask();
            let shown = format!("{:?}", redactor.event(Event::Notice(cut)));
            assert!(!leaks(&shown), "{kept} kept");
        }
        // The redacted form's own mark is no cut to mask again.
        assert_eq!(redactor.line(SHOWN), SHOWN);
        assert_eq!(
            redactor.line(&format!("a {SHOWN} b")),
            format!("a {SHOWN} b")
        );
    }

    #[test]
    fn a_key_whose_start_a_cut_dropped_is_masked() {
        let redactor = mask();
        for kept in CUT_TAIL_SHOWN..KEY.len() {
            let text = format!("stderr: {CUT_MARK}{} rest", &KEY[KEY.len() - kept..]);
            let shown = redactor.line(&text);
            assert_eq!(shown, format!("stderr: {CUT_MARK}{SHOWN} rest"), "{kept}");
            let mut redactor = mask();
            let shown = format!("{:?}", redactor.event(Event::Error(text)));
            assert!(!leaks(&shown), "{kept} kept");
        }
        // A shorter end shows nothing the redacted form hides; it stays.
        let short_end = format!("{CUT_MARK}{}", &KEY[KEY.len() - 5..]);
        assert_eq!(redactor.line(&short_end), short_end);
    }

    #[test]
    fn a_flush_never_releases_a_long_start_of_the_key() {
        let mut redactor = mask();
        // The text ends inside the key: what is held is the key's start.
        assert_eq!(redactor.text(format!("x {}", &KEY[..30])), "x ");
        assert_eq!(redactor.flush(), SHOWN);
        // And before another event.
        assert_eq!(redactor.text(KEY[..CUT_SHOWN].to_owned()), "");
        let events = redactor.event(Event::Notice("next".into()));
        assert!(
            matches!(&events[..], [Event::Text(held), Event::Notice(_)] if held == SHOWN),
            "{events:?}"
        );
        // A start too short to show anything hidden is released as it was.
        assert_eq!(redactor.text(KEY[..CUT_SHOWN - 1].to_owned()), "");
        assert_eq!(redactor.flush(), KEY[..CUT_SHOWN - 1]);
    }

    #[test]
    fn whole_occurrences_are_masked() {
        let redactor = mask();
        assert_eq!(
            redactor.line(&format!("a {KEY} b {KEY}{KEY}")),
            format!("a {SHOWN} b {SHOWN}{SHOWN}")
        );
        assert_eq!(redactor.line("nothing here"), "nothing here");
        assert_eq!(SHOWN, crate::auth::check_key(KEY).unwrap().redacted());
    }

    #[test]
    fn a_key_split_across_deltas_is_masked() {
        let mut redactor = mask();
        let mut out = String::new();
        for chunk in [
            format!("before {}", &KEY[..7]),
            KEY[7..20].to_owned(),
            format!("{} after", &KEY[20..]),
        ] {
            out.push_str(&redactor.text(chunk));
        }
        out.push_str(&redactor.flush());
        assert_eq!(out, format!("before {SHOWN} after"));
        assert!(!leaks(&out), "{out}");

        // The same through events, and at every split point.
        for cut in 1..KEY.len() {
            let mut redactor = mask();
            let mut events = redactor.event(Event::Text(format!("x{}", &KEY[..cut])));
            events.extend(redactor.event(Event::Text(format!("{}y", &KEY[cut..]))));
            events.extend(redactor.event(Event::Finished {
                outcome: Outcome::Completed,
            }));
            let text = joined(&events);
            assert_eq!(text, format!("x{SHOWN}y"), "cut at {cut}");
            assert!(!leaks(&text));
            assert!(matches!(events.last(), Some(Event::Finished { .. })));
        }
    }

    #[test]
    fn text_that_only_looks_like_the_start_is_released() {
        let mut redactor = mask();
        // Held back while it could still be the key: nothing shows yet.
        assert_eq!(redactor.text("say sk-ant-".into()), "say ");
        // A later chunk that does not continue the key releases it.
        assert_eq!(redactor.text("thing".into()), "sk-ant-thing");
        assert_eq!(redactor.flush(), "");
        // Held text comes out, unchanged and first, before any other event.
        assert_eq!(redactor.text("sk-ant-".into()), "");
        let events = redactor.event(Event::Notice("next".into()));
        assert!(
            matches!(&events[..], [Event::Text(held), Event::Notice(notice)]
            if held == "sk-ant-" && notice == "next")
        );
        // Text whose end could not begin the key is never held.
        assert_eq!(redactor.text("plain words.".into()), "plain words.");
        // A last `s` could begin it: it waits for the next chunk alone.
        assert_eq!(redactor.text("yes".into()), "ye");
        assert_eq!(redactor.text(", no".into()), "s, no");
        assert!(redactor.event(Event::Text(String::new())).is_empty());
    }

    #[test]
    fn a_long_start_of_the_key_that_diverges_is_masked() {
        const AFTER: &str = "... [truncated] more";
        for len in 1..KEY.len() {
            let text = format!("x {}{AFTER}", &KEY[..len]);
            let expected = if len >= CUT_SHOWN {
                format!("x {SHOWN}{AFTER}")
            } else {
                text.clone()
            };
            // Streamed, split at every position.
            for split in 0..=text.len() {
                let mut redactor = mask();
                let mut out = redactor.text(text[..split].to_owned());
                out.push_str(&redactor.text(text[split..].to_owned()));
                out.push_str(&redactor.flush());
                assert_eq!(out, expected, "{len} long, split at {split}");
                if len >= CUT_SHOWN {
                    assert!(!out.contains(&KEY[..11]), "{len} long, split at {split}");
                }
            }
            // Through `line`, anywhere in the text.
            let shown = mask().line(&text);
            assert_eq!(shown, expected, "{len} long");
            let shown = mask().line(&format!("{text} and {text}"));
            assert_eq!(shown, format!("{expected} and {expected}"), "{len} long");
        }
    }

    #[test]
    fn every_string_field_is_masked() {
        let s = || format!("<{KEY}>");
        let events = vec![
            Event::Ready { session: s() },
            Event::Models(vec![ModelInfo {
                selection: s(),
                id: Some(s()),
                name: s(),
                description: s(),
            }]),
            Event::ModelSelected(s()),
            Event::Effort(Some(s())),
            Event::User(s()),
            Event::Tool(ToolCall {
                id: s(),
                name: s(),
                target: s(),
                phase: ToolPhase::Done,
                detail: s(),
            }),
            Event::Approval {
                id: 1,
                detail: s(),
                summary: ApprovalSummary {
                    action: s(),
                    command: Some(s()),
                    files: vec![s(), s()],
                    cwd: Some(s()),
                    scope: s(),
                },
            },
            Event::Usage(s()),
            Event::Finished {
                outcome: Outcome::Other(s()),
            },
            Event::Skills(vec![SkillInfo {
                name: s(),
                description: s(),
                aliases: vec![s()],
                argument_hint: s(),
                path: Some(PathBuf::from(s())),
            }]),
            Event::Hook {
                name: s(),
                event: s(),
                outcome: HookOutcome::Decided(s()),
                detail: s(),
            },
            Event::Notice(s()),
            Event::Error(s()),
        ];
        let mut redactor = mask();
        for event in events {
            let shown = format!("{:?}", redactor.event(event.clone()));
            assert!(!shown.contains(KEY), "{shown}");
            assert!(!leaks(&shown), "{shown}");
            // Every field that held the key now holds its redacted form.
            let before = format!("{event:?}").matches(KEY).count();
            assert_eq!(shown.matches(SHOWN).count(), before, "{shown}");
        }
        let mut redactor = mask();
        let text = joined(&redactor.event(Event::Text(s())));
        let text = text + &joined(&redactor.event(Event::Stopped));
        assert_eq!(text, format!("<{SHOWN}>"));
    }
}
