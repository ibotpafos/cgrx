use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::path::Path;

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Start,
    Phase,
    Attempt,
    Finish,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Context,
    Coding,
    Waiting,
    Verification,
    Untracked,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
enum EventType {
    #[serde(rename = "task_lifecycle")]
    TaskLifecycle,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Event {
    event: EventType,
    task_id: String,
    sequence: u64,
    timestamp_ms: u64,
    kind: Kind,
    #[serde(skip_serializing_if = "Option::is_none")]
    phase: Option<Phase>,
    #[serde(skip_serializing_if = "Option::is_none")]
    success: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_tokens: Option<u64>,
}

impl Event {
    pub(crate) fn parse(line: &[u8]) -> Result<Self, String> {
        let event: Self =
            serde_json::from_slice(line).map_err(|_| "invalid task lifecycle event".to_owned())?;
        let valid_id = event.task_id.len() == 32
            && event
                .task_id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        let valid_fields = match event.kind {
            Kind::Attempt => event.phase.is_none() && event.success.is_some(),
            _ => {
                (event.kind == Kind::Phase) == event.phase.is_some()
                    && event.success.is_none()
                    && event.input_tokens.is_none()
                    && event.output_tokens.is_none()
            }
        };
        if !valid_id || !valid_fields || (event.kind == Kind::Start) != (event.sequence == 0) {
            return Err("invalid task lifecycle event".into());
        }
        Ok(event)
    }
}

pub(crate) fn append(path: &Path) -> Result<(), String> {
    let mut input = Vec::new();
    io::stdin()
        .take(4097)
        .read_to_end(&mut input)
        .map_err(|error| error.to_string())?;
    if input.len() > 4096 {
        return Err("task lifecycle event exceeds 4 KiB".into());
    }
    let event = Event::parse(&input)?;
    let mut line = serde_json::to_vec(&event).map_err(|error| error.to_string())?;
    line.push(b'\n');
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| error.to_string())?;
    let written = file.write(&line).map_err(|error| error.to_string())?;
    if written != line.len() {
        return Err("short write to usage log".into());
    }
    Ok(())
}

#[derive(Default)]
pub(crate) struct Tasks(BTreeMap<String, Task>);

#[derive(Default)]
struct Task {
    events: BTreeMap<u64, Event>,
    conflict: bool,
}

#[derive(Default, Serialize)]
struct Tokens {
    total: u64,
    observed: usize,
}

impl Tokens {
    fn record(&mut self, count: Option<u64>) -> Result<(), String> {
        if let Some(count) = count {
            add(&mut self.total, count)?;
            self.observed += 1;
        }
        Ok(())
    }
}

fn add(total: &mut u64, value: u64) -> Result<(), String> {
    *total = total
        .checked_add(value)
        .ok_or("task lifecycle total exceeds u64")?;
    Ok(())
}

impl Tasks {
    pub(crate) fn insert(&mut self, event: Event) {
        let task = self.0.entry(event.task_id.clone()).or_default();
        match task.events.entry(event.sequence) {
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert(event);
            }
            std::collections::btree_map::Entry::Occupied(slot) => {
                task.conflict |= slot.get() != &event;
            }
        }
    }

    pub(crate) fn report(&self) -> Result<Option<Value>, String> {
        if self.0.is_empty() {
            return Ok(None);
        }
        let mut complete = 0;
        let mut elapsed_ms = 0;
        let mut phase_ms = BTreeMap::<&Phase, u64>::new();
        let mut attempts = 0;
        let mut first_pass_successes = 0;
        let mut first_pass_observed = 0;
        let mut input_tokens = Tokens::default();
        let mut output_tokens = Tokens::default();
        for task in self.0.values() {
            let Some((_, first)) = task.events.first_key_value() else {
                continue;
            };
            let last = task.events.last_key_value().expect("nonempty task").1;
            if task.conflict
                || first.kind != Kind::Start
                || last.kind != Kind::Finish
                || last.sequence != (task.events.len() - 1) as u64
                || !task
                    .events
                    .values()
                    .map(|event| event.timestamp_ms)
                    .is_sorted()
                || task
                    .events
                    .values()
                    .filter(|event| event.kind == Kind::Finish)
                    .count()
                    != 1
            {
                continue;
            }
            complete += 1;
            add(&mut elapsed_ms, last.timestamp_ms - first.timestamp_ms)?;
            let mut phase = None;
            let mut previous_ms = first.timestamp_ms;
            let mut first_attempt = None;
            for event in task.events.values() {
                if let Some(phase) = phase {
                    add(
                        phase_ms.entry(phase).or_default(),
                        event.timestamp_ms - previous_ms,
                    )?;
                }
                previous_ms = event.timestamp_ms;
                if let Some(next) = &event.phase {
                    phase = (next != &Phase::Untracked).then_some(next);
                }
                if let Some(success) = event.success {
                    attempts += 1;
                    first_attempt.get_or_insert(success);
                    input_tokens.record(event.input_tokens)?;
                    output_tokens.record(event.output_tokens)?;
                }
            }
            if let Some(success) = first_attempt {
                first_pass_observed += 1;
                first_pass_successes += usize::from(success);
            }
        }
        Ok(Some(json!({
            "complete": complete,
            "incomplete": self.0.len() - complete,
            "elapsed_ms": elapsed_ms,
            "phase_ms": phase_ms,
            "attempts": attempts,
            "first_pass": {"successes": first_pass_successes, "observed": first_pass_observed},
            "input_tokens": input_tokens,
            "output_tokens": output_tokens,
        })))
    }
}
