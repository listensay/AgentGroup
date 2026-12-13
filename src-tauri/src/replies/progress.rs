use serde::Serialize;
use tauri::{AppHandle, Emitter};

use super::Job;

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct ReplyProgress {
    job_id: i64,
    agent_id: String,
    message_id: String,
    kind: &'static str,
    text: String,
}

fn clean_progress(text: &str) -> Option<String> {
    let mut clean = String::with_capacity(text.len());
    let mut escape = false;
    for character in text.chars() {
        if escape {
            if character.is_ascii_alphabetic() {
                escape = false;
            }
            continue;
        }
        if character == '\u{1b}' {
            escape = true;
            continue;
        }
        if character == '\r' {
            continue;
        }
        clean.push(character);
    }
    let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() {
        return None;
    }
    Some(clean.chars().take(500).collect())
}

pub(super) fn emit_progress(app: &AppHandle, job: &Job, text: &str) {
    let Some(text) = clean_progress(text) else {
        return;
    };
    let _ = app.emit(
        "reply-progress",
        ReplyProgress {
            job_id: job.id,
            agent_id: job.agent_id.clone(),
            message_id: job.request_id.clone(),
            kind: "step",
            text,
        },
    );
}
