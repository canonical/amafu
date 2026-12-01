use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::Duration;

use amafu_install_wizard::facts::MachineFacts;
use amafu_install_wizard::keys::KeyDecoder;
use amafu_install_wizard::{Request, Wizard};
use amafu_installation::Stage;
use amafu_installation::answers::Answers;
use rustix::termios::{OptionalActions, Termios, tcgetattr, tcsetattr};

pub type Installer = Arc<dyn Fn(&Answers, &mut dyn FnMut(Stage)) -> anyhow::Result<String> + Send + Sync>;

const ESCAPE_WAIT: Duration = Duration::from_millis(80);
const HIDE_CURSOR: &str = "\x1b[?25l";
const SHOW_CURSOR: &str = "\x1b[?25h";

enum Event {
    Input(Vec<u8>),
    Progress(Stage),
    Finished(Result<String, String>),
}

fn read_keys(events: &Sender<Event>) {
    let mut input = std::io::stdin().lock();
    let mut buffer = [0_u8; 64];
    while let Ok(read) = input.read(&mut buffer) {
        if read == 0 || events.send(Event::Input(buffer[..read].to_vec())).is_err() {
            return;
        }
    }
}

fn make_raw() -> std::io::Result<Termios> {
    let stdin = std::io::stdin();
    let original = tcgetattr(&stdin)?;
    let mut settings = original.clone();
    settings.make_raw();
    tcsetattr(&stdin, OptionalActions::Now, &settings)?;
    Ok(original)
}

fn restore(original: &Termios) -> std::io::Result<()> {
    let mut output = std::io::stdout().lock();
    output.write_all(format!("{SHOW_CURSOR}\x1b[0m\x1b[2J\x1b[H").as_bytes())?;
    output.flush()?;
    tcsetattr(std::io::stdin(), OptionalActions::Now, original)?;
    Ok(())
}

fn draw(wizard: &Wizard) -> std::io::Result<()> {
    let mut output = std::io::stdout().lock();
    output.write_all(HIDE_CURSOR.as_bytes())?;
    output.write_all(wizard.frame().terminal_text().as_bytes())?;
    output.flush()
}

fn start_installation(installer: &Installer, answers: Answers, events: Sender<Event>) {
    let installer = Arc::clone(installer);
    std::thread::spawn(move || {
        let progress = events.clone();
        let outcome = installer(&answers, &mut |stage| {
            let _ = progress.send(Event::Progress(stage));
        });
        let _ = events.send(Event::Finished(outcome.map_err(|error| format!("{error:#}"))));
    });
}

pub fn run_wizard(facts: MachineFacts, installer: &Installer) -> std::io::Result<()> {
    let original = make_raw()?;
    let outcome = drive(facts, installer);
    restore(&original)?;
    outcome
}

fn drive(facts: MachineFacts, installer: &Installer) -> std::io::Result<()> {
    let (events, received) = mpsc::channel();
    let input_events = events.clone();
    std::thread::spawn(move || read_keys(&input_events));
    let mut wizard = Wizard::new(facts);
    let mut decoder = KeyDecoder::default();
    draw(&wizard)?;
    loop {
        let keys = match received.recv_timeout(ESCAPE_WAIT) {
            Ok(Event::Input(bytes)) => decoder.feed(&bytes),
            Ok(Event::Progress(stage)) => {
                wizard.progressed(stage);
                Vec::new()
            }
            Ok(Event::Finished(outcome)) => {
                wizard.finished(outcome);
                Vec::new()
            }
            Err(RecvTimeoutError::Timeout) => {
                let keys = decoder.flush();
                if keys.is_empty() {
                    continue;
                }
                keys
            }
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        for key in keys {
            match wizard.handle(key) {
                Request::Nothing => {}
                Request::Install(answers) => start_installation(installer, *answers, events.clone()),
                Request::CheckInvitation { .. } => {
                    wizard.invitation_checked(Err(String::from(
                        "Joining a cluster is not available in this version yet.",
                    )));
                }
                Request::Restart => return Ok(()),
            }
        }
        draw(&wizard)?;
    }
}
