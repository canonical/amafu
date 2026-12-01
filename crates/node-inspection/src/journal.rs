use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

use amafu_interfaces::{LogQuery, NodeLog};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

pub const JOURNAL_DIRECTORY: &str = "logs";
const ROTATE_AT_BYTES: u64 = 16 * 1024 * 1024;
const CURRENT_SUFFIX: &str = ".log";
const PREVIOUS_SUFFIX: &str = ".previous.log";
const READ_CHUNK_BYTES: u64 = 64 * 1024;

struct OpenJournal {
    path: PathBuf,
    file: File,
    written: u64,
}

impl OpenJournal {
    fn open(path: PathBuf) -> io::Result<Self> {
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let written = file.metadata()?.len();
        Ok(Self { path, file, written })
    }

    fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.written + bytes.len() as u64 > ROTATE_AT_BYTES {
            let previous = previous_path(&self.path);
            std::fs::rename(&self.path, previous)?;
            *self = Self::open(self.path.clone())?;
        }
        self.file.write_all(bytes)?;
        self.written += bytes.len() as u64;
        Ok(())
    }
}

fn previous_path(current: &Path) -> PathBuf {
    let name = current.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    current.with_file_name(format!("{}{PREVIOUS_SUFFIX}", name.trim_end_matches(CURRENT_SUFFIX)))
}

#[derive(Default)]
pub struct Journal {
    open: Mutex<Option<OpenJournal>>,
}

impl Journal {
    pub fn global() -> &'static Self {
        static JOURNAL: OnceLock<Journal> = OnceLock::new();
        JOURNAL.get_or_init(Self::default)
    }

    pub fn open(&self, directory: &Path, name: &str) -> io::Result<()> {
        std::fs::create_dir_all(directory)?;
        let journal = OpenJournal::open(directory.join(format!("{name}{CURRENT_SUFFIX}")))?;
        *self.open.lock().unwrap_or_else(PoisonError::into_inner) = Some(journal);
        Ok(())
    }

    fn append(&self, bytes: &[u8]) {
        if let Some(journal) = self.open.lock().unwrap_or_else(PoisonError::into_inner).as_mut()
            && journal.append(bytes).is_err()
        {
            let _ = io::stderr().write_all(b"the node journal cannot be written\n");
        }
    }
}

#[derive(Default)]
pub struct JournalWriter;

impl Write for JournalWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        Journal::global().append(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
pub struct ConsoleWriter;

impl Write for ConsoleWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let _ = io::stdout().write_all(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let _ = io::stdout().flush();
        Ok(())
    }
}

fn timestamp_of(line: &str) -> Option<OffsetDateTime> {
    let rest = line.strip_prefix("{\"timestamp\":\"")?;
    let end = rest.find('"')?;
    OffsetDateTime::parse(&rest[..end], &Rfc3339).ok()
}

fn is_wanted(line: &str, since: Option<OffsetDateTime>) -> bool {
    match (since, timestamp_of(line)) {
        (Some(since), Some(at)) => at >= since,
        (Some(_), None) => false,
        (None, _) => true,
    }
}

fn newest_lines(path: &Path, query: &LogQuery) -> io::Result<Vec<(Option<OffsetDateTime>, String)>> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let length = file.metadata()?.len();
    let mut start = length;
    let mut tail = Vec::new();
    loop {
        let read_from = start.saturating_sub(READ_CHUNK_BYTES);
        let mut chunk = vec![0; usize::try_from(start - read_from).unwrap_or_default()];
        file.seek(SeekFrom::Start(read_from))?;
        file.read_exact(&mut chunk)?;
        chunk.extend_from_slice(&tail);
        tail = chunk;
        start = read_from;
        let text = String::from_utf8_lossy(&tail);
        let complete: Vec<&str> = text.lines().skip(usize::from(start > 0)).collect();
        let reaches_back = query.since.is_some_and(|since| {
            complete.first().and_then(|line| timestamp_of(line)).is_some_and(|at| at < since)
        });
        if start == 0 || reaches_back || complete.len() > query.lines as usize {
            let lines = complete
                .into_iter()
                .filter(|line| is_wanted(line, query.since))
                .map(|line| (timestamp_of(line), line.to_owned()))
                .collect::<Vec<_>>();
            return Ok(lines);
        }
    }
}

pub fn read(directory: &Path, query: &LogQuery) -> io::Result<NodeLog> {
    let mut lines = Vec::new();
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(NodeLog::default()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|extension| extension == "log") {
            lines.extend(newest_lines(&path, query)?);
        }
    }
    lines.sort_by_key(|(at, _)| *at);
    let skip = lines.len().saturating_sub(query.lines as usize);
    Ok(NodeLog { lines: lines.into_iter().skip(skip).map(|(_, line)| line).collect() })
}

pub fn read_console(path: &Path, bytes: u64) -> io::Result<String> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        Err(error) => return Err(error),
    };
    let length = file.metadata()?.len();
    let start = length.saturating_sub(bytes);
    file.seek(SeekFrom::Start(start))?;
    let mut text = Vec::new();
    file.read_to_end(&mut text)?;
    Ok(String::from_utf8_lossy(&text).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(second: u32, message: &str) -> String {
        format!("{{\"timestamp\":\"2026-11-29T10:00:{second:02}.000000Z\",\"message\":\"{message}\"}}\n")
    }

    fn numbered(index: u32) -> String {
        let (second, micros) = (index / 10_000, (index % 10_000) * 100);
        format!(
            "{{\"timestamp\":\"2026-11-29T10:00:{second:02}.{micros:06}Z\",\"message\":\"line {index}\"}}\n"
        )
    }

    fn query(lines: u32, since: Option<&str>) -> LogQuery {
        LogQuery { lines, since: since.map(|since| OffsetDateTime::parse(since, &Rfc3339).unwrap()) }
    }

    #[test]
    fn the_newest_lines_of_every_journal_are_merged_in_time_order() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("init.log"), line(1, "init") + &line(4, "late init")).unwrap();
        std::fs::write(directory.path().join("control.log"), line(2, "control") + &line(3, "more")).unwrap();
        let log = read(directory.path(), &query(3, None)).unwrap();
        let messages: Vec<String> = log
            .lines
            .iter()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()["message"].to_string())
            .collect();
        assert_eq!(messages, ["\"control\"", "\"more\"", "\"late init\""]);
    }

    #[test]
    fn lines_older_than_asked_for_are_left_out() {
        let directory = tempfile::tempdir().unwrap();
        let text: String = (0..50).map(|second| line(second, "tick")).collect();
        std::fs::write(directory.path().join("control.log"), text).unwrap();
        let log = read(directory.path(), &query(1000, Some("2026-11-29T10:00:45Z"))).unwrap();
        assert_eq!(log.lines.len(), 5);
    }

    #[test]
    fn a_long_journal_is_read_from_its_end() {
        let directory = tempfile::tempdir().unwrap();
        let text: String = (0..20_000).map(numbered).collect();
        std::fs::write(directory.path().join("control.log"), text).unwrap();
        let log = read(directory.path(), &query(2, None)).unwrap();
        assert!(log.lines[1].contains("line 19999"));
    }

    #[test]
    fn a_full_journal_starts_again_and_keeps_the_previous_one() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("control.log");
        std::fs::write(&path, vec![b'x'; usize::try_from(ROTATE_AT_BYTES).unwrap()]).unwrap();
        let mut journal = OpenJournal::open(path.clone()).unwrap();
        journal.append(line(1, "fresh").as_bytes()).unwrap();
        assert!(directory.path().join("control.previous.log").exists());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), line(1, "fresh"));
    }

    #[test]
    fn a_console_is_read_from_its_end() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("serial.log");
        std::fs::write(&path, "boot\nlogin: ").unwrap();
        assert_eq!(read_console(&path, 7).unwrap(), "login: ");
        assert_eq!(read_console(&directory.path().join("missing.log"), 7).unwrap(), "");
    }
}
