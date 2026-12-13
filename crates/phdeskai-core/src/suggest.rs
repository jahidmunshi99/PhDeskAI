//! The suggested next message: the AI ends its answer with one marked line saying what the user would
//! probably send next. PhDeskAI takes the line out of the answer and shows it as ghost text in the message box
//! (Tab accepts it; nothing is ever sent on its own). It costs a few output tokens, not an extra model call.

use crate::model::{Chat, Role};

const OPEN: &str = "[[next:";
const MAX: usize = 160;

/// What the AI is told (appended to PhDeskAI's own system prompt, or put before a message to another AI).
pub const INSTRUCTION: &str = "After your final answer of a turn, add one last line in exactly this form: [[next: <the short message the user would most likely send next, in their own words and language, at most 12 words>]]. It is shown to the user as a typing suggestion, not as part of your answer. Leave the line out when you asked the user a question, when nothing sensible follows, or in messages that only call tools.";

/// Splits an answer into (the answer without the marked line, the suggestion). Only a marker that ends the
/// text counts; an unfinished one (cut off mid-stream) is removed without giving a suggestion.
pub fn take(content: &str) -> (String, Option<String>) {
    let Some(at) = content.rfind(OPEN) else { return (content.to_string(), None) };
    let tail = &content[at + OPEN.len()..];
    let (inner, after) = match tail.find("]]") {
        Some(e) => (&tail[..e], &tail[e + 2..]),
        None => (tail, ""),
    };
    if !after.trim().is_empty() || inner.contains('\n') && tail.find("]]").is_some() && inner.trim().lines().count() > 1 {
        return (content.to_string(), None);
    }
    let clean = content[..at].trim_end().to_string();
    if tail.find("]]").is_none() {
        return (clean, None);
    }
    (clean, tidy(inner))
}

/// One short plain line, or nothing: no control characters, no markup that could pose as PhDeskAI's own text.
fn tidy(s: &str) -> Option<String> {
    let t: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    let t = t.trim_matches(|c: char| c == '"' || c == '\'' || c == '<' || c == '>' || c == '\u{201c}' || c == '\u{201d}').trim().to_string();
    if t.is_empty() || t.starts_with('/') {
        // Never suggest a slash command: accepting it would run something, not say something.
        return None;
    }
    Some(t.chars().take(MAX).collect())
}

/// After a run: takes the marked line out of every answer written since message `from`, and keeps the last
/// answer's suggestion on the chat. Returns whether anything changed (the caller saves the chat).
pub fn apply(chat: &mut Chat, from: usize, enabled: bool) -> bool {
    let mut changed = false;
    let mut found = None;
    let last_answer = chat.messages.iter().rposition(|m| m.role == Role::Assistant && !m.content.trim().is_empty());
    for i in from.min(chat.messages.len())..chat.messages.len() {
        if chat.messages[i].role != Role::Assistant || !chat.messages[i].content.contains(OPEN) {
            continue;
        }
        let (clean, s) = take(&chat.messages[i].content);
        if clean != chat.messages[i].content {
            chat.messages[i].content = clean;
            changed = true;
        }
        if Some(i) == last_answer {
            found = s;
        }
    }
    // A question card, a picture or a stopped run ends the turn without a suggestion.
    let ends_with_answer = chat.messages.last().is_some_and(|m| m.role == Role::Assistant && m.images.is_empty());
    let new = if enabled && ends_with_answer { found } else { None };
    if chat.suggest != new {
        chat.suggest = new;
        changed = true;
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Message;

    #[test]
    fn the_marked_line_is_taken_out_and_tidied() {
        assert_eq!(take("Done.\n\n[[next: run the tests now]]"), ("Done.".into(), Some("run the tests now".into())));
        assert_eq!(take("Done.\n[[next:  \"ok   push it\" ]]  \n"), ("Done.".into(), Some("ok push it".into())));
        // Cut off mid-stream: removed, no suggestion.
        assert_eq!(take("Done.\n[[next: run the"), ("Done.".into(), None));
        // Not at the end: it is part of the answer.
        assert_eq!(take("Write [[next: x]] in the file.").1, None);
        assert_eq!(take("Write [[next: x]] in the file.").0, "Write [[next: x]] in the file.");
        assert_eq!(take("plain answer"), ("plain answer".into(), None));
        // Never a slash command, never empty, never long.
        assert_eq!(take("a\n[[next: /handoff auto]]").1, None);
        assert_eq!(take("a\n[[next:   ]]").1, None);
        assert_eq!(take(&format!("a\n[[next: {}]]", "x".repeat(500))).1.unwrap().chars().count(), 160);
        assert_eq!(take("a\n[[next: one\u{7}two\u{1b}[31m]]").1.unwrap(), "one two [31m");
    }

    #[test]
    fn only_the_last_answer_of_the_run_suggests() {
        let mut c: Chat = serde_json::from_value(serde_json::json!({ "id": "c1", "title": "t", "mode": "chat", "created": 0, "updated": 0 })).unwrap();
        let mut u = Message::new(Role::User);
        u.content = "hi".into();
        let mut a1 = Message::new(Role::Assistant);
        a1.content = "Looking.\n[[next: early]]".into();
        let mut a2 = Message::new(Role::Assistant);
        a2.content = "All done.\n[[next: commit it]]".into();
        c.messages = vec![u, a1, a2];
        assert!(apply(&mut c, 0, true));
        assert_eq!(c.suggest.as_deref(), Some("commit it"));
        assert_eq!(c.messages[1].content, "Looking.");
        assert_eq!(c.messages[2].content, "All done.");
        // Switched off: the line is still removed, nothing is suggested.
        c.messages[2].content = "All done.\n[[next: commit it]]".into();
        apply(&mut c, 0, false);
        assert_eq!((c.suggest.clone(), c.messages[2].content.as_str()), (None, "All done."));
    }
}
