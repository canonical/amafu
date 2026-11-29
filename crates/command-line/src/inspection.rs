use std::fmt::Write;
use std::time::Duration;

use amafu_api::ApiClient;
use serde_json::Value;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::output::OutputFormat;

const FOLLOW_EVERY: Duration = Duration::from_secs(2);
const FOLLOW_LINES: u32 = 1000;
const CONSOLE_OVERLAP: usize = 256;

fn timestamp_of(line: &str) -> Option<OffsetDateTime> {
    let value: Value = serde_json::from_str(line).ok()?;
    OffsetDateTime::parse(value.get("timestamp")?.as_str()?, &Rfc3339).ok()
}

#[must_use]
pub fn readable_line(line: &str) -> String {
    let Ok(Value::Object(entry)) = serde_json::from_str::<Value>(line) else {
        return line.to_owned();
    };
    let text = |key: &str| entry.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
    let time = text("timestamp").get(..19).unwrap_or_default().replace('T', " ");
    let mut readable = format!("{time} {:<5}", text("level"));
    if let Some(Value::Object(fields)) = entry.get("fields") {
        if let Some(message) = fields.get("message").and_then(Value::as_str) {
            let _ = write!(readable, " {message}");
        }
        for (key, value) in fields.iter().filter(|(key, _)| *key != "message") {
            match value {
                Value::String(text) => {
                    let _ = write!(readable, " {key}={text}");
                }
                other => {
                    let _ = write!(readable, " {key}={other}");
                }
            }
        }
    }
    readable
}

fn print_line(line: &str, format: OutputFormat) {
    if format == OutputFormat::Table {
        println!("{}", readable_line(line));
    } else {
        println!("{line}");
    }
}

pub async fn node_log(
    client: &ApiClient,
    node: &str,
    lines: u32,
    since: Option<OffsetDateTime>,
    follow: bool,
    format: OutputFormat,
) -> anyhow::Result<()> {
    let mut printed = client.node_log(node, lines, since).await?.lines;
    for line in &printed {
        print_line(line, format);
    }
    if !follow {
        return Ok(());
    }
    loop {
        tokio::time::sleep(FOLLOW_EVERY).await;
        let last = printed.iter().rev().find_map(|line| timestamp_of(line));
        let fresh = client.node_log(node, FOLLOW_LINES, last.or(since)).await?.lines;
        let unseen: Vec<String> = fresh.into_iter().filter(|line| !printed.contains(line)).collect();
        for line in &unseen {
            print_line(line, format);
        }
        let keep = printed.len().saturating_sub(FOLLOW_LINES as usize);
        printed.drain(..keep);
        printed.extend(unseen);
    }
}

#[must_use]
pub fn unseen_console_text<'text>(previous: &str, current: &'text str) -> &'text str {
    if previous.is_empty() {
        return current;
    }
    let overlap_start = previous.char_indices().rev().nth(CONSOLE_OVERLAP - 1).map_or(0, |(index, _)| index);
    let overlap = &previous[overlap_start..];
    match current.rfind(overlap) {
        Some(found) => &current[found + overlap.len()..],
        None => current,
    }
}

pub async fn vm_console(client: &ApiClient, vm: &str, bytes: u64, follow: bool) -> anyhow::Result<()> {
    let mut previous = client.vm_console(vm, bytes).await?.text;
    print!("{previous}");
    if !follow {
        return Ok(());
    }
    loop {
        tokio::time::sleep(FOLLOW_EVERY).await;
        let current = client.vm_console(vm, bytes).await?.text;
        print!("{}", unseen_console_text(&previous, &current));
        previous = current;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_line_reads_as_time_level_message_and_fields() {
        let line = r#"{"timestamp":"2026-11-29T10:00:01.123456Z","level":"WARN","fields":{"message":"renewing the lease took long","node":"node-2","took":"4.1s"},"target":"amafu"}"#;
        assert_eq!(
            readable_line(line),
            "2026-11-29 10:00:01 WARN  renewing the lease took long node=node-2 took=4.1s"
        );
        assert_eq!(readable_line("plain text"), "plain text");
    }

    #[test]
    fn only_the_new_end_of_a_console_is_printed_again() {
        let previous = "boot\nlogin: ".repeat(40);
        let current = format!("{previous}root\n");
        assert_eq!(unseen_console_text(&previous, &current), "root\n");
        assert_eq!(unseen_console_text("", "first"), "first");
        assert_eq!(unseen_console_text("gone", "all new"), "all new");
    }
}
