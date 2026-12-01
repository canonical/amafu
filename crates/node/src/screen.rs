use std::io::Write;

pub fn line(text: impl AsRef<str>) {
    let mut output = std::io::stdout().lock();
    let _ = output.write_all(format!("{}\n", text.as_ref()).as_bytes());
    let _ = output.flush();
}
