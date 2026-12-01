use std::path::Path;

use amafu_boot_slots::EspLayout;
use amafu_boot_slots::bundle::extract;
use amafu_boot_slots::environment::GrubEnvironment;
use amafu_domain::kinds::node::BootSlot;
use amafu_node_configuration::NodeConfiguration;

use crate::media::VerifiedImage;

const INSTALLED_SLOT: BootSlot = BootSlot::First;

pub fn stage(
    staging: &Path,
    image: &VerifiedImage,
    configuration: &NodeConfiguration,
) -> std::io::Result<u64> {
    if staging.exists() {
        std::fs::remove_dir_all(staging)?;
    }
    let layout = EspLayout::new(staging);
    extract(&image.boot_loader_bundle, staging)?;
    let files = extract(&image.image_bundle, &layout.slot_directory(INSTALLED_SLOT))?;
    let manifest = serde_json::to_vec_pretty(&image.image).map_err(std::io::Error::other)?;
    std::fs::write(layout.manifest(INSTALLED_SLOT), manifest)?;
    let shipped = layout.shipped_boot_loader_configuration(INSTALLED_SLOT);
    if let Some(directory) = layout.boot_loader_configuration().parent() {
        std::fs::create_dir_all(directory)?;
    }
    std::fs::copy(shipped, layout.boot_loader_configuration())?;
    std::fs::create_dir_all(layout.shared_directory())?;
    std::fs::write(layout.environment(), GrubEnvironment::default().render())?;
    let text = serde_yaml_ng::to_string(configuration).map_err(std::io::Error::other)?;
    std::fs::write(layout.node_configuration(), text)?;
    Ok(files)
}
