pub mod facts;
pub mod form;
pub mod keys;
pub mod render;
pub mod style;

use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;

use amafu_domain::MacAddress;
use amafu_domain::kinds::node::NodeRole;
use amafu_domain::{NodeName, ZoneName};
use amafu_installation::Stage;
use amafu_installation::answers::{
    ANSWERS_VERSION, Answers, ClusterAnswer, DiskAnswer, NetworkAnswer, NodeAnswer,
};
use amafu_installation::layout::{DiskLayout, DiskUse};
use amafu_network::links::is_valid_vlan;
use amafu_network::{BondConfiguration, BondMode, HashPolicy, LacpRate, StaticAddress};

use crate::facts::{InterfaceFact, MachineFacts, human_size};
use crate::form::{ChoiceOption, Element, Field, Form, Outcome};
use crate::keys::Key;
use crate::render::Frame;
use crate::style::{Line, Style};

const DEFAULT_SPLIT_DATA_GIBIBYTES: u64 = 200;
const KEYS: &str = "[Tab] next  [Space] choose  [Enter] continue  [Esc] back";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Screen {
    Welcome,
    Cluster,
    NewCluster,
    JoinCode,
    Network,
    Invitation,
    Disk,
    Machine,
    Summary,
    Installing,
    Installed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invitation {
    pub cluster: String,
    pub roles: BTreeSet<NodeRole>,
    pub zone: Option<ZoneName>,
    pub proposed_name: NodeName,
    pub minutes_left: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Nothing,
    CheckNetwork { network: NetworkAnswer, cluster_address: Option<Ipv4Addr> },
    CheckInvitation { code: String, address: Option<Ipv4Addr>, network: NetworkAnswer },
    Install(Box<Answers>),
    Restart,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    Passed,
    Warning(String),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkCheck {
    pub label: String,
    pub outcome: CheckOutcome,
}

const BOND_MODES: [(BondMode, &str); 3] = [
    (BondMode::ActiveBackup, "active-backup"),
    (BondMode::Lacp, "802.3ad (LACP, needs switch set-up)"),
    (BondMode::BalanceXor, "balance-xor"),
];

#[derive(Debug, Clone, Default)]
struct Draft {
    creates: bool,
    cluster: Option<ClusterAnswer>,
    network: Option<NetworkAnswer>,
    accepted_network: Option<NetworkAnswer>,
    network_checks: Vec<NetworkCheck>,
    invitation: Option<Invitation>,
    disk: Option<DiskAnswer>,
    node: Option<NodeAnswer>,
}

#[derive(Debug, Clone)]
pub struct Wizard {
    facts: MachineFacts,
    screen: Screen,
    forms: BTreeMap<Screen, Form>,
    draft: Draft,
    message: Option<(String, Style)>,
    progress: Vec<Stage>,
}

fn text_field(id: &'static str, label: &str, value: &str, width: usize, hint: &str) -> Element {
    Element::Field {
        id,
        field: Field::Text { label: label.to_owned(), value: value.to_owned(), width, hint: hint.to_owned() },
    }
}

fn line(text: impl Into<String>) -> Element {
    Element::Line(Line::plain(text))
}

fn styled(text: impl Into<String>, style: Style) -> Element {
    Element::Line(Line::styled(text, style))
}

fn blank() -> Element {
    Element::Line(Line::default())
}

fn button(id: &'static str, label: &str) -> Element {
    Element::Field { id, field: Field::Button { label: label.to_owned() } }
}

fn option(text: String, is_enabled: bool) -> ChoiceOption {
    ChoiceOption { text, is_enabled }
}

fn parse_addresses(text: &str) -> Result<Vec<Ipv4Addr>, String> {
    text.split([',', ' '])
        .filter(|part| !part.is_empty())
        .map(|part| part.parse().map_err(|_| format!("{part} is not an IPv4 address")))
        .collect()
}

fn stage_text(stage: Stage) -> &'static str {
    match stage {
        Stage::Staging => "Preparing the boot files from the stick",
        Stage::Erasing => "Erasing the disk",
        Stage::Partitioning => "Creating the partitions",
        Stage::Formatting => "Formatting amafu-boot and amafu-data",
        Stage::Copying => "Writing the boot loader and the image",
        Stage::Checking => "Checking every file written against the stick",
    }
}

const STAGES: [Stage; 6] =
    [Stage::Staging, Stage::Erasing, Stage::Partitioning, Stage::Formatting, Stage::Copying, Stage::Checking];

impl Wizard {
    #[must_use]
    pub fn new(facts: MachineFacts) -> Self {
        let mut wizard = Self {
            facts,
            screen: Screen::Welcome,
            forms: BTreeMap::new(),
            draft: Draft::default(),
            message: None,
            progress: Vec::new(),
        };
        wizard.open(Screen::Welcome);
        wizard
    }

    #[must_use]
    pub fn screen(&self) -> Screen {
        self.screen
    }

    fn open(&mut self, screen: Screen) {
        self.screen = screen;
        if !self.forms.contains_key(&screen) {
            let form = self.build(screen);
            self.forms.insert(screen, form);
        }
    }

    fn reopen(&mut self, screen: Screen) {
        self.forms.remove(&screen);
        self.open(screen);
    }

    fn build(&self, screen: Screen) -> Form {
        let elements = match screen {
            Screen::Welcome => self.welcome(),
            Screen::Cluster => vec![
                blank(),
                Element::Field {
                    id: "mode",
                    field: Field::Choice {
                        options: vec![
                            option(String::from("Create a new cluster"), true),
                            option(String::from("Join an existing cluster"), true),
                        ],
                        selected: 0,
                    },
                },
                blank(),
                styled("  Create: this machine becomes the cluster's first core member.", Style::Dim),
                styled("  Join: type the join code shown on a core member's console,", Style::Dim),
                styled("  or one made with  amafu node invite  or the dashboard.", Style::Dim),
            ],
            Screen::NewCluster => vec![
                blank(),
                text_field("name", "Cluster name", "", 24, ""),
                blank(),
                text_field("address", "Address", "", 20, "optional, such as 10.0.0.50/24"),
                blank(),
                styled("  The dashboard and the API answer on the cluster address.", Style::Dim),
                blank(),
                line("  No accounts are created now. After the first start, the console"),
                line("  shows a setup code; the first person to sign in with it becomes"),
                line("  the administrator."),
            ],
            Screen::JoinCode => vec![
                blank(),
                text_field("code", "Join code", "", 16, ""),
                blank(),
                styled("  Shown on the console of any core member, under the dashboard", Style::Dim),
                styled("  address. Codes from  amafu node invite  work too.", Style::Dim),
                blank(),
                text_field("address", "Cluster", "", 16, "blank: find it on the network"),
                blank(),
                styled("  The code is checked with the cluster once the network is set up.", Style::Dim),
            ],
            Screen::Network => self.network(),
            Screen::Invitation => self.invitation(),
            Screen::Disk => self.disk(),
            Screen::Machine => Self::machine(),
            Screen::Summary => self.summary(),
            Screen::Installing | Screen::Installed => Vec::new(),
        };
        Form::new(elements)
    }

    fn welcome(&self) -> Vec<Element> {
        let facts = &self.facts;
        let ok = |is_fine: bool| if is_fine { ("ok", Style::Good) } else { ("missing", Style::Bad) };
        let row = |label: &str, value: String, (verdict, style): (&str, Style)| {
            Element::Line(Line::plain(format!("  {label:<11} {value:<52}")).then(verdict, style))
        };
        let secure_boot = match facts.secure_boot {
            Some(true) => "UEFI, Secure Boot on",
            Some(false) => "UEFI, Secure Boot off",
            None => "UEFI",
        };
        let linked = facts.interfaces.iter().filter(|interface| interface.has_link).count();
        let mut elements = vec![
            blank(),
            Element::Line(Line::styled(
                format!("Amafu {} will be installed on this machine.", facts.version),
                Style::Bold,
            )),
            blank(),
            row("Image", format!("{}, signed by {}", facts.version, facts.signed_by), ("ok", Style::Good)),
            row("Firmware", secure_boot.to_owned(), ("ok", Style::Good)),
            row("Processors", facts.processors.clone(), ok(facts.has_virtualisation)),
            row(
                "Memory",
                format!("{} GiB", facts.memory_gibibytes()),
                ok(facts.memory_gibibytes() >= facts::SMALLEST_MEMORY_GIBIBYTES),
            ),
            row(
                "Disks",
                format!(
                    "{} found, {} can be installed on",
                    facts.disks.len(),
                    facts.installable_disks().len()
                ),
                ok(!facts.installable_disks().is_empty()),
            ),
            row(
                "Network",
                format!("{} found, {linked} with a link", facts.interfaces.len()),
                ok(!facts.interfaces.is_empty()),
            ),
            row("Clock", facts.clock.clone(), ("check", Style::Warning)),
            blank(),
        ];
        let blockers = facts.blockers();
        if blockers.is_empty() {
            elements.push(line("Nothing is written to this machine until you confirm the summary."));
            elements.push(blank());
            elements.push(button("continue", "Continue"));
        } else {
            for blocker in blockers {
                elements.push(styled(format!("Amafu cannot be installed: {blocker}."), Style::Bad));
            }
        }
        elements
    }

    fn network(&self) -> Vec<Element> {
        let interfaces = &self.facts.interfaces;
        let first_linked = interfaces.iter().position(|interface| interface.has_link).unwrap_or(0);
        let options = interfaces
            .iter()
            .map(|interface| {
                let link = if interface.has_link { "up" } else { "no carrier" };
                let speed = interface
                    .speed_megabits
                    .map_or_else(|| String::from("-"), |speed| format!("{} Gb/s", speed / 1000));
                option(format!("{:<10} {link:<12} {speed:<9} {}", interface.name, interface.mac), true)
            })
            .collect();
        let picked = (0..interfaces.len()).map(|index| index == first_linked).collect();
        vec![
            line("Pick the interface on the nodes' network; pick two or more to bond them."),
            styled("      INTERFACE  LINK         SPEED     MAC", Style::Dim),
            Element::Field {
                id: "interfaces",
                field: Field::Picks { options, picked, cursor: first_linked },
            },
            blank(),
            Element::Field {
                id: "mode",
                field: Field::Cycle {
                    label: String::from("Bond mode"),
                    options: BOND_MODES.iter().map(|(_, label)| (*label).to_owned()).collect(),
                    selected: 0,
                },
            },
            text_field("vlan", "VLAN ID", "", 4, "optional, 1 to 4094"),
            text_field("address", "Address", "", 20, "such as 10.0.0.11/24"),
            text_field("gateway", "Gateway", "", 20, ""),
            text_field("resolvers", "DNS servers", "", 20, "separated by commas"),
        ]
    }

    fn invitation(&self) -> Vec<Element> {
        let Some(invitation) = &self.draft.invitation else {
            return vec![line("Checking the join code...")];
        };
        let roles: Vec<&str> = invitation.roles.iter().map(|role| role_name(*role)).collect();
        let zone = invitation.zone.as_ref().map_or_else(|| String::from("none"), ToString::to_string);
        vec![
            blank(),
            Element::Line(Line::plain("  Cluster       ").then(invitation.cluster.clone(), Style::Bold)),
            Element::Line(
                Line::plain("  Joins as      ")
                    .then(roles.join(", "), Style::Bold)
                    .then(format!(", in zone {zone}"), Style::Normal),
            ),
            line(format!("  Code          works once, {} minutes left", invitation.minutes_left)),
            blank(),
            text_field("name", "Node name", invitation.proposed_name.as_str(), 20, "proposed by the cluster"),
            blank(),
            button("continue", "Continue"),
        ]
    }

    fn disk(&self) -> Vec<Element> {
        let disks = &self.facts.disks;
        let selected = disks.iter().position(|disk| !disk.is_installer).unwrap_or(0);
        let options = disks
            .iter()
            .map(|disk| {
                let note = if disk.is_installer { "stick" } else { "" };
                option(
                    format!(
                        "{:<9} {:<9} {:<6} {:<21} {:<14} {note}",
                        disk.name,
                        human_size(disk.size_bytes),
                        disk.class,
                        disk.model,
                        disk.serial
                    ),
                    !disk.is_installer,
                )
            })
            .collect();
        let is_alone = self.facts.installable_disks().len() == 1;
        let splits_by_default = !self.draft.creates && is_alone;
        let mut elements = vec![
            Element::Line(
                Line::plain("Choose the disk Amafu starts from. ").then("It is erased.", Style::Bold),
            ),
            blank(),
            styled("      DISK      SIZE      CLASS  MODEL                 SERIAL", Style::Dim),
            Element::Field { id: "disk", field: Field::Choice { options, selected } },
            blank(),
            line("Use of the disk"),
            Element::Field {
                id: "use",
                field: Field::Choice {
                    options: vec![
                        option(String::from("All of it for Amafu's own data"), true),
                        option(String::from("Split it, and give the rest to distributed storage"), true),
                    ],
                    selected: usize::from(splits_by_default),
                },
            },
            text_field(
                "data",
                "Amafu's data",
                &DEFAULT_SPLIT_DATA_GIBIBYTES.to_string(),
                6,
                "GiB when split, at least 64",
            ),
        ];
        if self.draft.creates {
            elements.push(blank());
            elements.push(styled(
                "This machine is a core member: storage traffic on its disk slows the cluster store.",
                Style::Warning,
            ));
        }
        elements
    }

    fn machine() -> Vec<Element> {
        vec![
            blank(),
            text_field("name", "Node name", "node-1", 20, "lowercase letters, digits, hyphens"),
            text_field("zone", "Zone", "", 20, "optional; zones fail independently"),
            blank(),
            Element::Field {
                id: "core",
                field: Field::Check {
                    label: String::from("core      holds the store, serves the API and dashboard"),
                    hint: String::new(),
                    is_checked: true,
                    is_locked: true,
                },
            },
            Element::Field {
                id: "compute",
                field: Field::Check {
                    label: String::from("compute   runs VMs and containers"),
                    hint: String::new(),
                    is_checked: true,
                    is_locked: false,
                },
            },
            blank(),
            styled("A cluster starts with one core member.", Style::Dim),
        ]
    }

    fn summary(&self) -> Vec<Element> {
        let Some(answers) = self.answers() else {
            return vec![styled("Some answers are missing; go back with Esc.", Style::Bad)];
        };
        let disk = self.facts.disks.iter().find(|disk| disk.name == answers.disk.device);
        let disk_text = disk.map_or_else(String::new, |disk| human_size(disk.size_bytes));
        let disk_use = match answers.disk.disk_use() {
            DiskUse::Whole => String::from("all of it"),
            DiskUse::Split { data_gibibytes } => {
                format!("{data_gibibytes} GiB for Amafu, rest for storage")
            }
        };
        let cluster = match &answers.cluster {
            ClusterAnswer::Create { name, address } => format!(
                "new: {name}{}",
                address.map_or_else(String::new, |address| format!(", address {address}"))
            ),
            ClusterAnswer::Join { .. } => {
                format!(
                    "join {}",
                    self.draft.invitation.as_ref().map_or("", |invitation| invitation.cluster.as_str())
                )
            }
        };
        let network = &answers.network;
        let roles: Vec<&str> = self.final_roles(&answers).iter().map(|role| role_name(*role)).collect();
        let mut elements = vec![
            Element::Line(
                Line::plain("Check before writing. ").then("Nothing has been written yet.", Style::Bold),
            ),
            blank(),
            line(format!("  Cluster    {cluster}")),
            line(format!(
                "  Network    {}{}  {}{}",
                network.interface_name(),
                network.bond.as_ref().map_or_else(String::new, |bond| format!(
                    " ({} of {})",
                    bond.mode.label(),
                    bond.members.len()
                )),
                network.address,
                network.gateway.map_or_else(String::new, |gateway| format!("  gateway {gateway}"))
            )),
            Element::Line(
                Line::plain(format!("  Disk       {}  {disk_text}, {disk_use}  ", answers.disk.device))
                    .then("erased", Style::Bad),
            ),
            line(format!(
                "  Node       {}{}  as {}",
                answers.node.name,
                answers.node.zone.as_ref().map_or_else(String::new, |zone| format!("  in zone {zone}")),
                roles.join(", ")
            )),
            line(format!("  Image      {} into slot a", self.facts.version)),
            blank(),
        ];
        elements.push(text_field("confirm", "Type the disk's name to erase it and install:", "", 10, ""));
        elements.push(blank());
        elements.push(button("install", "Install"));
        elements.push(blank());
        elements.push(styled("  The answers are saved as install.yaml on the stick.", Style::Dim));
        elements
    }

    fn final_roles(&self, answers: &Answers) -> BTreeSet<NodeRole> {
        match (&answers.cluster, &self.draft.invitation) {
            (ClusterAnswer::Join { .. }, Some(invitation)) => invitation.roles.clone(),
            _ => answers.node.roles.clone(),
        }
    }

    #[must_use]
    pub fn answers(&self) -> Option<Answers> {
        Some(Answers {
            version: ANSWERS_VERSION,
            cluster: self.draft.cluster.clone()?,
            network: self.draft.network.clone()?,
            disk: self.draft.disk.clone()?,
            node: self.draft.node.clone()?,
        })
    }

    fn form(&self) -> &Form {
        &self.forms[&self.screen]
    }

    fn accept(&mut self) -> Result<Request, String> {
        let form = self.form().clone();
        match self.screen {
            Screen::Welcome => {
                if !self.facts.blockers().is_empty() {
                    return Err(String::from("This machine cannot run Amafu."));
                }
                self.open(Screen::Cluster);
            }
            Screen::Cluster => {
                self.draft.creates = form.choice("mode") == 0;
                self.open(if self.draft.creates { Screen::NewCluster } else { Screen::JoinCode });
            }
            Screen::NewCluster => {
                let name = form.text("name");
                if name.is_empty() {
                    return Err(String::from("Give the cluster a name."));
                }
                let address_text = form.text("address");
                let address = if address_text.is_empty() {
                    None
                } else {
                    Some(address_text.parse::<StaticAddress>().map_err(|error| error.to_string())?)
                };
                self.draft.cluster = Some(ClusterAnswer::Create { name, address });
                self.open(Screen::Network);
            }
            Screen::JoinCode => {
                let code = form.text("code").to_ascii_uppercase();
                if code.chars().filter(char::is_ascii_alphanumeric).count() != 12 {
                    return Err(String::from(
                        "A join code has 12 letters and digits, such as R7QK-M2TX-D9HF.",
                    ));
                }
                let address_text = form.text("address");
                let address = if address_text.is_empty() {
                    None
                } else {
                    Some(
                        address_text
                            .parse::<Ipv4Addr>()
                            .map_err(|_| format!("{address_text} is not an IPv4 address"))?,
                    )
                };
                self.draft.cluster = Some(ClusterAnswer::Join { code, address });
                self.open(Screen::Network);
            }
            Screen::Network => return self.accept_network(&form),
            Screen::Invitation => {
                let name = NodeName::new(form.text("name")).map_err(|error| error.to_string())?;
                let invitation = self.draft.invitation.clone().ok_or("The join code was not checked yet.")?;
                self.draft.node = Some(NodeAnswer { name, zone: invitation.zone, roles: invitation.roles });
                self.open(Screen::Disk);
            }
            Screen::Disk => {
                self.accept_disk(&form)?;
                if self.draft.creates {
                    self.open(Screen::Machine);
                } else {
                    self.reopen(Screen::Summary);
                }
            }
            Screen::Machine => {
                let name = NodeName::new(form.text("name")).map_err(|error| error.to_string())?;
                let zone_text = form.text("zone");
                let zone = if zone_text.is_empty() {
                    None
                } else {
                    Some(ZoneName::new(zone_text).map_err(|error| error.to_string())?)
                };
                let mut roles = BTreeSet::from([NodeRole::Core]);
                if form.checked("compute") {
                    roles.insert(NodeRole::Compute);
                }
                self.draft.node = Some(NodeAnswer { name, zone, roles });
                self.reopen(Screen::Summary);
            }
            Screen::Summary => return self.accept_summary(&form),
            Screen::Installing => {}
            Screen::Installed => return Ok(Request::Restart),
        }
        Ok(Request::Nothing)
    }

    fn network_from(&self, form: &Form) -> Result<NetworkAnswer, String> {
        let chosen: Vec<&InterfaceFact> =
            form.picked("interfaces").iter().filter_map(|index| self.facts.interfaces.get(*index)).collect();
        let (interface, bond) = match chosen.as_slice() {
            [] => return Err(String::from("Pick an interface.")),
            [single] => (Some(single.name.clone()), None),
            members => {
                let members = members
                    .iter()
                    .map(|member| member.mac.parse::<MacAddress>().map_err(|error| error.to_string()))
                    .collect::<Result<Vec<_>, _>>()?;
                let mode = BOND_MODES.get(form.cycled("mode")).map_or(BondMode::default(), |(mode, _)| *mode);
                let bond = BondConfiguration {
                    mode,
                    members,
                    hash_policy: HashPolicy::default(),
                    lacp_rate: LacpRate::default(),
                };
                (None, Some(bond))
            }
        };
        let vlan_text = form.text("vlan");
        let vlan = if vlan_text.is_empty() {
            None
        } else {
            Some(
                vlan_text
                    .parse::<u16>()
                    .ok()
                    .filter(|vlan| is_valid_vlan(*vlan))
                    .ok_or("A VLAN ID is from 1 to 4094.")?,
            )
        };
        let address = form.text("address").parse::<StaticAddress>().map_err(|error| error.to_string())?;
        let gateway_text = form.text("gateway");
        let gateway = if gateway_text.is_empty() {
            None
        } else {
            Some(
                gateway_text
                    .parse::<Ipv4Addr>()
                    .map_err(|_| format!("{gateway_text} is not an IPv4 address"))?,
            )
        };
        let resolvers = parse_addresses(&form.text("resolvers"))?;
        Ok(NetworkAnswer { interface, bond, vlan, address, gateway, resolvers })
    }

    fn cluster_address(&self) -> Option<Ipv4Addr> {
        match &self.draft.cluster {
            Some(ClusterAnswer::Create { address, .. }) => address.map(|address| address.address),
            _ => None,
        }
    }

    fn accept_network(&mut self, form: &Form) -> Result<Request, String> {
        let network = self.network_from(form)?;
        if self.draft.accepted_network.as_ref() == Some(&network) {
            return Ok(self.network_accepted(network));
        }
        self.draft.network = Some(network.clone());
        self.draft.network_checks.clear();
        self.draft.accepted_network = None;
        self.message = Some((String::from("Checking the network..."), Style::Warning));
        Ok(Request::CheckNetwork { network, cluster_address: self.cluster_address() })
    }

    fn network_accepted(&mut self, network: NetworkAnswer) -> Request {
        self.draft.network = Some(network.clone());
        if let Some(ClusterAnswer::Join { code, address }) = self.draft.cluster.clone() {
            self.draft.invitation = None;
            self.reopen(Screen::Invitation);
            return Request::CheckInvitation { code, address, network };
        }
        self.message = None;
        self.open(Screen::Disk);
        Request::Nothing
    }

    pub fn network_checked(&mut self, checks: Vec<NetworkCheck>) -> Request {
        let Some(network) = self.draft.network.clone() else {
            return Request::Nothing;
        };
        let has_failure = checks.iter().any(|check| matches!(check.outcome, CheckOutcome::Failed(_)));
        let has_warning = checks.iter().any(|check| matches!(check.outcome, CheckOutcome::Warning(_)));
        self.draft.network_checks = checks;
        if has_failure {
            self.message = Some((String::from("Fix the network before going on."), Style::Bad));
            return Request::Nothing;
        }
        self.draft.accepted_network = Some(network.clone());
        if has_warning {
            self.message = Some((String::from("Press Enter again to go on anyway."), Style::Warning));
            return Request::Nothing;
        }
        self.network_accepted(network)
    }

    fn check_lines(&self) -> Vec<Line> {
        self.draft
            .network_checks
            .iter()
            .map(|check| match &check.outcome {
                CheckOutcome::Passed => {
                    Line::styled("  ok    ", Style::Good).then(check.label.clone(), Style::Normal)
                }
                CheckOutcome::Warning(detail) => Line::styled("  warn  ", Style::Warning)
                    .then(format!("{}: {detail}", check.label), Style::Normal),
                CheckOutcome::Failed(detail) => Line::styled("  fail  ", Style::Bad)
                    .then(format!("{}: {detail}", check.label), Style::Normal),
            })
            .collect()
    }

    fn accept_disk(&mut self, form: &Form) -> Result<(), String> {
        let disk = self
            .facts
            .disks
            .get(form.choice("disk"))
            .filter(|disk| !disk.is_installer)
            .ok_or("Choose a disk.")?;
        let disk_use = if form.choice("use") == 1 {
            let data_gibibytes = form
                .text("data")
                .parse::<u64>()
                .map_err(|_| String::from("Give Amafu's data size in GiB."))?;
            DiskUse::Split { data_gibibytes }
        } else {
            DiskUse::Whole
        };
        DiskLayout::plan(disk.size_bytes, disk_use).map_err(|error| error.to_string())?;
        self.draft.disk = Some(DiskAnswer::new(disk.name.clone(), disk_use));
        Ok(())
    }

    fn accept_summary(&mut self, form: &Form) -> Result<Request, String> {
        let answers = self.answers().ok_or("Some answers are missing.")?;
        if form.text("confirm") != answers.disk.device {
            return Err(format!("Type {} to confirm that it is erased.", answers.disk.device));
        }
        self.screen = Screen::Installing;
        self.progress.clear();
        Ok(Request::Install(Box::new(answers)))
    }

    fn back(&mut self) {
        let previous = match self.screen {
            Screen::Welcome | Screen::Installing | Screen::Installed => return,
            Screen::Cluster => Screen::Welcome,
            Screen::NewCluster | Screen::JoinCode => Screen::Cluster,
            Screen::Network if self.draft.creates => Screen::NewCluster,
            Screen::Network => Screen::JoinCode,
            Screen::Invitation => Screen::Network,
            Screen::Disk if self.draft.creates => Screen::Network,
            Screen::Disk => Screen::Invitation,
            Screen::Summary if self.draft.creates => Screen::Machine,
            Screen::Machine | Screen::Summary => Screen::Disk,
        };
        self.message = None;
        self.open(previous);
    }

    pub fn handle(&mut self, key: Key) -> Request {
        if matches!(self.screen, Screen::Installing) {
            return Request::Nothing;
        }
        if self.screen == Screen::Installed {
            return if key == Key::Enter { Request::Restart } else { Request::Nothing };
        }
        let outcome = self.forms.get_mut(&self.screen).map_or(Outcome::Stay, |form| form.handle(key));
        match outcome {
            Outcome::Stay => {
                self.message = None;
                Request::Nothing
            }
            Outcome::Back => {
                self.back();
                Request::Nothing
            }
            Outcome::Submit | Outcome::Pressed(_) => match self.accept() {
                Ok(request) => {
                    self.message = None;
                    request
                }
                Err(message) => {
                    self.message = Some((message, Style::Bad));
                    Request::Nothing
                }
            },
        }
    }

    pub fn invitation_checked(&mut self, checked: Result<Invitation, String>) {
        match checked {
            Ok(invitation) => {
                self.draft.invitation = Some(invitation);
                self.reopen(Screen::Invitation);
                self.message =
                    Some((String::from("The cluster accepted the code; both sides proved it."), Style::Good));
            }
            Err(reason) => {
                self.open(Screen::JoinCode);
                self.message = Some((reason, Style::Bad));
            }
        }
    }

    pub fn progressed(&mut self, stage: Stage) {
        self.progress.push(stage);
    }

    pub fn finished(&mut self, outcome: Result<String, String>) {
        match outcome {
            Ok(device) => {
                self.screen = Screen::Installed;
                self.message =
                    Some((format!("Amafu {} is installed on {device}.", self.facts.version), Style::Good));
            }
            Err(reason) => {
                self.open(Screen::Summary);
                self.message = Some((format!("The installation failed: {reason}"), Style::Bad));
            }
        }
    }

    fn title(&self) -> (&'static str, &'static str) {
        match self.screen {
            Screen::Welcome => ("Welcome", "1 of 7"),
            Screen::Cluster => ("Cluster", "2 of 7"),
            Screen::NewCluster => ("New cluster", "3 of 7"),
            Screen::JoinCode => ("Join a cluster", "3 of 7"),
            Screen::Network => ("Network", "4 of 7"),
            Screen::Invitation => ("Join a cluster", "4 of 7"),
            Screen::Disk => ("Install disk", "5 of 7"),
            Screen::Machine => ("This machine", "6 of 7"),
            Screen::Summary => ("Summary", "7 of 7"),
            Screen::Installing => ("Installing", "7 of 7"),
            Screen::Installed => ("Installed", "7 of 7"),
        }
    }

    fn progress_lines(&self) -> Vec<Line> {
        let mut lines = vec![Line::default(), Line::styled("Installing", Style::Bold), Line::default()];
        for (index, stage) in STAGES.iter().enumerate() {
            let state = if self.progress.contains(stage) && self.progress.last() != Some(stage) {
                Line::styled("  done   ", Style::Good)
            } else if self.progress.last() == Some(stage) {
                Line::styled("   ..    ", Style::Warning)
            } else {
                Line::styled("         ", Style::Dim)
            };
            let text_style = if self.progress.contains(stage) { Style::Normal } else { Style::Dim };
            lines.push(state.then(stage_text(STAGES[index]), text_style));
        }
        let done = self.progress.len().saturating_sub(1);
        let width = 56;
        let filled = done * width / STAGES.len();
        lines.push(Line::default());
        lines.push(Line::plain(format!(
            "  [{}{}]  {}%",
            "█".repeat(filled),
            "░".repeat(width - filled),
            done * 100 / STAGES.len()
        )));
        lines
    }

    #[must_use]
    pub fn frame(&self) -> Frame {
        let (title, position) = self.title();
        let mut body = match self.screen {
            Screen::Installing => self.progress_lines(),
            Screen::Installed => vec![
                Line::default(),
                Line::plain("  Remove the installer stick, then press Enter to restart."),
                Line::plain("  The machine starts Amafu from its own disk."),
                Line::default(),
                Line::styled("                               [ Restart ]", Style::Selected),
            ],
            Screen::Network => {
                let mut lines = self.form().lines();
                lines.extend(self.check_lines());
                lines
            }
            _ => self.form().lines(),
        };
        if let Some((message, style)) = &self.message {
            body.push(Line::default());
            body.extend(Line::wrapped(message, render::INNER, *style));
        }
        let keys = match self.screen {
            Screen::Welcome => "[Enter] continue",
            Screen::Summary => "[Tab] next  [Enter] install  [Esc] back",
            Screen::Installing => "Writing the disk; do not remove the stick",
            Screen::Installed => "[Enter] restart",
            _ => KEYS,
        };
        Frame::framed(title, position, &body, keys)
    }
}

fn role_name(role: NodeRole) -> &'static str {
    match role {
        NodeRole::Core => "core",
        NodeRole::Compute => "compute",
        NodeRole::Dashboard => "dashboard",
    }
}
