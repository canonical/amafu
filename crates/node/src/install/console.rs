use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::Duration;

use amafu_install_wizard::facts::MachineFacts;
use amafu_install_wizard::keys::KeyDecoder;
use std::net::Ipv4Addr;

use amafu_install_wizard::{Invitation, NetworkCheck, Request, Wizard};
use amafu_installation::Stage;
use amafu_installation::answers::{Answers, NetworkAnswer};
use rustix::termios::{OptionalActions, Termios, tcgetattr, tcsetattr};

pub type Installer = Arc<dyn Fn(&Answers, &mut dyn FnMut(Stage)) -> anyhow::Result<String> + Send + Sync>;
pub type NetworkChecker = Arc<dyn Fn(&NetworkAnswer, Option<Ipv4Addr>) -> Vec<NetworkCheck> + Send + Sync>;
pub type InvitationChecker =
    Arc<dyn Fn(&str, Option<Ipv4Addr>, &NetworkAnswer) -> Result<Invitation, String> + Send + Sync>;

#[derive(Clone)]
pub struct Actions {
    pub install: Installer,
    pub check_network: NetworkChecker,
    pub check_invitation: InvitationChecker,
}

const ESCAPE_WAIT: Duration = Duration::from_millis(80);
const HIDE_CURSOR: &str = "\x1b[?25l";
const SHOW_CURSOR: &str = "\x1b[?25h";

enum Event {
    Input(Vec<u8>),
    Progress(Stage),
    Finished(Result<String, String>),
    NetworkChecked(Vec<NetworkCheck>),
    InvitationChecked(Result<Invitation, String>),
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

fn in_background(events: &Sender<Event>, work: impl FnOnce() -> Event + Send + 'static) {
    let events = events.clone();
    std::thread::spawn(move || {
        let _ = events.send(work());
    });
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

pub fn run_wizard(facts: MachineFacts, actions: &Actions) -> std::io::Result<()> {
    let original = make_raw()?;
    let outcome = drive(facts, actions);
    restore(&original)?;
    outcome
}

fn perform(request: Request, actions: &Actions, events: &Sender<Event>) -> bool {
    match request {
        Request::Nothing => {}
        Request::Install(answers) => start_installation(&actions.install, *answers, events.clone()),
        Request::CheckNetwork { network, cluster_address } => {
            let check = Arc::clone(&actions.check_network);
            in_background(events, move || Event::NetworkChecked(check(&network, cluster_address)));
        }
        Request::CheckInvitation { code, address, network } => {
            let check = Arc::clone(&actions.check_invitation);
            in_background(events, move || Event::InvitationChecked(check(&code, address, &network)));
        }
        Request::Restart => return true,
    }
    false
}

fn drive(facts: MachineFacts, actions: &Actions) -> std::io::Result<()> {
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
            Ok(Event::NetworkChecked(checks)) => {
                let request = wizard.network_checked(checks);
                if perform(request, actions, &events) {
                    return Ok(());
                }
                Vec::new()
            }
            Ok(Event::InvitationChecked(checked)) => {
                wizard.invitation_checked(checked);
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
            if perform(wizard.handle(key), actions, &events) {
                return Ok(());
            }
        }
        draw(&wizard)?;
    }
}
