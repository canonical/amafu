use amafu_install_wizard::facts::{DiskFact, InterfaceFact, MachineFacts};
use amafu_install_wizard::keys::Key;
use amafu_install_wizard::render::{HEIGHT, WIDTH};
use amafu_install_wizard::{CheckOutcome, NetworkCheck, Request, Screen, Wizard};
use amafu_installation::answers::ClusterAnswer;
use amafu_installation::layout::{DiskUse, GIBIBYTE};

fn facts() -> MachineFacts {
    MachineFacts {
        version: String::from("26.12.1"),
        signed_by: String::from("6526dcca"),
        secure_boot: Some(true),
        processors: String::from("8 × AMD EPYC, AMD-V"),
        has_virtualisation: true,
        memory_bytes: 32 * GIBIBYTE,
        clock: String::from("2026-12-01 10:00 UTC"),
        disks: vec![
            DiskFact {
                name: String::from("sda"),
                size_bytes: 2_000_000_000,
                class: String::from("usb"),
                model: String::from("Stick"),
                serial: String::from("S1"),
                partitions: vec![String::from("amafu-installer")],
                is_installer: true,
            },
            DiskFact {
                name: String::from("nvme0n1"),
                size_bytes: 1_000_204_886_016,
                class: String::from("ssd"),
                model: String::from("Samsung 990 PRO"),
                serial: String::from("S6Z1"),
                partitions: Vec::new(),
                is_installer: false,
            },
        ],
        interfaces: vec![
            InterfaceFact {
                name: String::from("eno1"),
                has_link: true,
                speed_megabits: Some(10_000),
                mac: String::from("3c:ec:ef:00:00:01"),
            },
            InterfaceFact {
                name: String::from("eno2"),
                has_link: true,
                speed_megabits: Some(10_000),
                mac: String::from("3c:ec:ef:00:00:02"),
            },
        ],
    }
}

fn typing(wizard: &mut Wizard, text: &str) {
    for character in text.chars() {
        assert_eq!(wizard.handle(Key::Character(character)), Request::Nothing);
    }
}

fn passed(label: &str) -> NetworkCheck {
    NetworkCheck { label: label.to_owned(), outcome: CheckOutcome::Passed }
}

fn to_address(wizard: &mut Wizard) {
    for _ in 0..3 {
        wizard.handle(Key::Tab);
    }
}

fn assert_frame_fits(wizard: &Wizard) {
    let text = wizard.frame().plain_text();
    let rows: Vec<&str> = text.lines().collect();
    assert_eq!(rows.len(), HEIGHT, "{text}");
    assert!(rows.iter().all(|row| row.chars().count() == WIDTH), "{text}");
}

#[test]
fn creating_a_cluster_on_a_split_disk_asks_every_question_once_and_asks_to_type_the_disk() {
    let mut wizard = Wizard::new(facts());
    assert_frame_fits(&wizard);
    wizard.handle(Key::Enter);
    assert_eq!(wizard.screen(), Screen::Cluster);
    wizard.handle(Key::Enter);
    assert_eq!(wizard.screen(), Screen::NewCluster);
    wizard.handle(Key::Enter);
    assert!(wizard.frame().plain_text().contains("Give the cluster a name."));
    typing(&mut wizard, "prod-east");
    wizard.handle(Key::Tab);
    typing(&mut wizard, "10.0.0.50/24");
    wizard.handle(Key::Enter);
    assert_eq!(wizard.screen(), Screen::Network);
    to_address(&mut wizard);
    typing(&mut wizard, "10.0.0.11/24");
    wizard.handle(Key::Tab);
    typing(&mut wizard, "10.0.0.1");
    wizard.handle(Key::Tab);
    typing(&mut wizard, "10.0.0.2");
    let Request::CheckNetwork { network, cluster_address } = wizard.handle(Key::Enter) else {
        panic!("the network was not sent for checking");
    };
    assert_eq!(network.interface.as_deref(), Some("eno1"));
    assert_eq!(cluster_address, Some("10.0.0.50".parse().unwrap()));
    assert_eq!(wizard.network_checked(vec![passed("10.0.0.11 is free")]), Request::Nothing);
    assert_eq!(wizard.screen(), Screen::Disk);
    assert_frame_fits(&wizard);
    wizard.handle(Key::Tab);
    wizard.handle(Key::Down);
    wizard.handle(Key::Enter);
    assert_eq!(wizard.screen(), Screen::Machine);
    wizard.handle(Key::Enter);
    assert_eq!(wizard.screen(), Screen::Summary);
    assert_frame_fits(&wizard);
    wizard.handle(Key::Enter);
    assert!(wizard.frame().plain_text().contains("Type nvme0n1 to confirm"));
    typing(&mut wizard, "nvme0n1");
    let Request::Install(answers) = wizard.handle(Key::Enter) else {
        panic!("the summary did not start the installation");
    };
    assert_eq!(wizard.screen(), Screen::Installing);
    assert!(
        matches!(answers.cluster, ClusterAnswer::Create { ref name, address: Some(_) } if name == "prod-east")
    );
    assert_eq!(answers.disk.device, "nvme0n1");
    assert_eq!(answers.disk.disk_use(), DiskUse::Split { data_gibibytes: 200 });
    assert_eq!(answers.node.name.as_str(), "node-1");
    wizard.finished(Ok(String::from("/dev/nvme0n1")));
    assert_eq!(wizard.screen(), Screen::Installed);
    assert_eq!(wizard.handle(Key::Enter), Request::Restart);
}

#[test]
fn escape_goes_back_and_keeps_what_was_typed() {
    let mut wizard = Wizard::new(facts());
    wizard.handle(Key::Enter);
    wizard.handle(Key::Enter);
    typing(&mut wizard, "lab");
    wizard.handle(Key::Escape);
    assert_eq!(wizard.screen(), Screen::Cluster);
    wizard.handle(Key::Enter);
    assert!(wizard.frame().plain_text().contains("[lab"));
}

#[test]
fn a_machine_without_virtualisation_stops_at_the_checks() {
    let mut facts = facts();
    facts.has_virtualisation = false;
    let mut wizard = Wizard::new(facts);
    assert!(wizard.frame().plain_text().contains("no hardware virtualisation"));
    wizard.handle(Key::Enter);
    assert_eq!(wizard.screen(), Screen::Welcome);
}

#[test]
fn a_join_code_is_checked_after_the_network_is_set() {
    let mut wizard = Wizard::new(facts());
    wizard.handle(Key::Enter);
    wizard.handle(Key::Down);
    wizard.handle(Key::Enter);
    assert_eq!(wizard.screen(), Screen::JoinCode);
    typing(&mut wizard, "r7qk-m2tx-d9hf");
    wizard.handle(Key::Enter);
    to_address(&mut wizard);
    typing(&mut wizard, "10.0.0.21/24");
    assert!(matches!(wizard.handle(Key::Enter), Request::CheckNetwork { cluster_address: None, .. }));
    let request = wizard.network_checked(vec![passed("10.0.0.21 is free")]);
    assert!(matches!(request, Request::CheckInvitation { ref code, .. } if code == "R7QK-M2TX-D9HF"));
    assert_eq!(wizard.screen(), Screen::Invitation);
    wizard.invitation_checked(Err(String::from("The code is wrong or has expired.")));
    assert_eq!(wizard.screen(), Screen::JoinCode);
    assert!(wizard.frame().plain_text().contains("wrong or has expired"));
}

#[test]
fn two_picked_interfaces_make_a_bond_and_a_failed_check_keeps_the_operator_on_the_network() {
    let mut wizard = Wizard::new(facts());
    wizard.handle(Key::Enter);
    wizard.handle(Key::Enter);
    typing(&mut wizard, "lab");
    wizard.handle(Key::Enter);
    wizard.handle(Key::Down);
    wizard.handle(Key::Character(' '));
    wizard.handle(Key::Tab);
    wizard.handle(Key::Right);
    wizard.handle(Key::Tab);
    typing(&mut wizard, "120");
    wizard.handle(Key::Tab);
    typing(&mut wizard, "10.0.120.11/24");
    let Request::CheckNetwork { network, .. } = wizard.handle(Key::Enter) else {
        panic!("the network was not sent for checking");
    };
    assert_eq!(network.interface_name(), "bond0.120");
    assert_eq!(network.bond.as_ref().unwrap().mode, amafu_network::BondMode::Lacp);
    let taken = NetworkCheck {
        label: String::from("10.0.120.11 is free"),
        outcome: CheckOutcome::Failed(String::from("3c:ec:ef:00:00:09 answers for it")),
    };
    assert_eq!(wizard.network_checked(vec![taken]), Request::Nothing);
    assert_eq!(wizard.screen(), Screen::Network);
    assert!(wizard.frame().plain_text().contains("answers for it"));
    let gateway = NetworkCheck {
        label: String::from("the gateway answers"),
        outcome: CheckOutcome::Warning(String::from("no answer from 10.0.120.1")),
    };
    assert!(matches!(wizard.handle(Key::Enter), Request::CheckNetwork { .. }));
    assert_eq!(wizard.network_checked(vec![gateway]), Request::Nothing);
    assert_eq!(wizard.screen(), Screen::Network);
    assert_eq!(wizard.handle(Key::Enter), Request::Nothing);
    assert_eq!(wizard.screen(), Screen::Disk);
}
