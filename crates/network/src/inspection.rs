use std::path::{Path, PathBuf};

use amafu_domain::kinds::node::{BondMemberReport, BondReport, UnderlayReport};
use amafu_interfaces::UnderlayLinks;

use crate::links::BOND_NAME;
use crate::underlay::UnderlayConfiguration;

const SYSFS_NET: &str = "/sys/class/net";

pub struct SysfsUnderlay {
    root: PathBuf,
    interface: String,
    vlan: Option<u16>,
    members: Option<Vec<String>>,
}

fn read_trimmed(path: &Path) -> String {
    std::fs::read_to_string(path).map(|text| text.trim().to_owned()).unwrap_or_default()
}

impl SysfsUnderlay {
    #[must_use]
    pub fn new(configuration: &UnderlayConfiguration, interface: String) -> Self {
        Self::at(Path::new(SYSFS_NET), configuration, interface)
    }

    #[must_use]
    pub fn at(root: &Path, configuration: &UnderlayConfiguration, interface: String) -> Self {
        Self {
            root: root.to_path_buf(),
            interface,
            vlan: configuration.vlan,
            members: configuration
                .bond
                .as_ref()
                .map(|bond| bond.members.iter().map(ToString::to_string).collect()),
        }
    }

    fn member(&self, name: &str) -> BondMemberReport {
        let link = self.root.join(name);
        BondMemberReport {
            name: name.to_owned(),
            mac: read_trimmed(&link.join("bonding_slave/perm_hwaddr")),
            has_link: read_trimmed(&link.join("carrier")) == "1",
            speed_megabits: read_trimmed(&link.join("speed")).parse().ok().filter(|speed| *speed > 0),
        }
    }

    fn bond(&self) -> Option<BondReport> {
        let expected = self.members.as_ref()?;
        let bonding = self.root.join(BOND_NAME).join("bonding");
        let mode =
            read_trimmed(&bonding.join("mode")).split_whitespace().next().unwrap_or_default().to_owned();
        let mut members: Vec<BondMemberReport> =
            read_trimmed(&bonding.join("slaves")).split_whitespace().map(|name| self.member(name)).collect();
        let missing: Vec<BondMemberReport> = expected
            .iter()
            .filter(|mac| !members.iter().any(|member| member.mac.eq_ignore_ascii_case(mac)))
            .map(|mac| BondMemberReport {
                name: format!("missing {mac}"),
                mac: mac.clone(),
                has_link: false,
                speed_megabits: None,
            })
            .collect();
        members.extend(missing);
        Some(BondReport { mode, members })
    }
}

impl UnderlayLinks for SysfsUnderlay {
    fn report(&self) -> Option<UnderlayReport> {
        Some(UnderlayReport { interface: self.interface.clone(), vlan: self.vlan, bond: self.bond() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::links::BondConfiguration;
    use crate::underlay::StaticAddress;

    #[test]
    fn a_bond_reports_its_mode_and_which_members_lost_their_link() {
        let root = tempfile::tempdir().unwrap();
        let bonding = root.path().join("bond0/bonding");
        std::fs::create_dir_all(&bonding).unwrap();
        std::fs::write(bonding.join("mode"), "active-backup 1\n").unwrap();
        std::fs::write(bonding.join("slaves"), "eth0 eth1\n").unwrap();
        for (name, carrier) in [("eth0", "1"), ("eth1", "0")] {
            let link = root.path().join(name);
            std::fs::create_dir_all(link.join("bonding_slave")).unwrap();
            std::fs::write(link.join("carrier"), carrier).unwrap();
            std::fs::write(link.join("speed"), "10000").unwrap();
            std::fs::write(link.join("bonding_slave/perm_hwaddr"), "3c:ec:ef:00:00:01").unwrap();
        }
        let mut configuration =
            UnderlayConfiguration::on_interface("eth0", "10.0.0.5/24".parse::<StaticAddress>().unwrap());
        configuration.interface = None;
        configuration.bond = Some(BondConfiguration {
            mode: crate::links::BondMode::ActiveBackup,
            members: vec!["3c:ec:ef:00:00:01".parse().unwrap(), "3c:ec:ef:00:00:02".parse().unwrap()],
            hash_policy: crate::links::HashPolicy::default(),
            lacp_rate: crate::links::LacpRate::default(),
        });
        configuration.vlan = Some(120);
        let report =
            SysfsUnderlay::at(root.path(), &configuration, String::from("bond0.120")).report().unwrap();
        assert_eq!(report.vlan, Some(120));
        assert_eq!(report.bond.as_ref().unwrap().mode, "active-backup");
        assert_eq!(report.members_down(), vec!["eth1", "missing 3c:ec:ef:00:00:02"]);
    }
}
