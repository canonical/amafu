use std::io::{self, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use amafu_domain::kinds::node::{BootReport, BootSlot, RefusedImage};
use amafu_domain::node_image::NodeImage;
use amafu_interfaces::{BootSlotError, BootSlots, TrustedImageKeys};

use crate::bundle::{download, extract, http_client};
use crate::environment::GrubEnvironment;
use crate::history::BootHistory;
use crate::layout::EspLayout;

const DOWNLOAD_FILE: &str = "node-image.tar.partial";

pub trait NodeRestart: Send + Sync {
    fn restart(&self) -> io::Result<()>;
}

struct SlotState {
    environment: GrubEnvironment,
    history: BootHistory,
    first: Option<NodeImage>,
    second: Option<NodeImage>,
}

impl SlotState {
    fn image(&self, slot: BootSlot) -> Option<&NodeImage> {
        match slot {
            BootSlot::First => self.first.as_ref(),
            BootSlot::Second => self.second.as_ref(),
        }
    }

    fn set_image(&mut self, slot: BootSlot, image: Option<NodeImage>) {
        match slot {
            BootSlot::First => self.first = image,
            BootSlot::Second => self.second = image,
        }
    }
}

pub struct EspBootSlots {
    layout: EspLayout,
    data_directory: PathBuf,
    booted: BootSlot,
    keys: TrustedImageKeys,
    http: reqwest::Client,
    restart: Arc<dyn NodeRestart>,
    state: Mutex<SlotState>,
}

fn write_failure(error: impl std::fmt::Display) -> BootSlotError {
    BootSlotError::Write(error.to_string())
}

fn error_chain<'error>(
    error: &'error (dyn std::error::Error + 'static),
) -> impl Iterator<Item = &'error (dyn std::error::Error + 'static)> {
    std::iter::successors(Some(error), |error| error.source())
}

fn unpack_failure(error: &io::Error) -> BootSlotError {
    let description = error_chain(error).map(ToString::to_string).collect::<Vec<_>>().join(": ");
    let is_storage = error_chain(error)
        .any(|cause| cause.downcast_ref::<io::Error>().is_some_and(|cause| cause.raw_os_error().is_some()));
    if is_storage { BootSlotError::Write(description) } else { BootSlotError::Mismatch(description) }
}

fn read_manifest(path: &Path) -> Option<NodeImage> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn write_environment(path: &Path, environment: GrubEnvironment) -> io::Result<()> {
    let mut file = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(path)?;
    file.seek(io::SeekFrom::Start(0))?;
    file.write_all(&environment.render())?;
    file.sync_all()
}

impl EspBootSlots {
    pub fn open(
        layout: EspLayout,
        data_directory: PathBuf,
        booted: BootSlot,
        keys: TrustedImageKeys,
        restart: Arc<dyn NodeRestart>,
    ) -> Result<Self, BootSlotError> {
        let environment = std::fs::read_to_string(layout.environment())
            .map(|block| GrubEnvironment::parse(&block))
            .unwrap_or_default();
        let history = BootHistory::load(&data_directory).after_booting(booted);
        history.save(&data_directory).map_err(write_failure)?;
        let state = SlotState {
            environment,
            history,
            first: read_manifest(&layout.manifest(BootSlot::First)),
            second: read_manifest(&layout.manifest(BootSlot::Second)),
        };
        Ok(Self {
            layout,
            data_directory,
            booted,
            keys,
            http: http_client()?,
            restart,
            state: Mutex::new(state),
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, SlotState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn remember_refusal(&self, image: &NodeImage, error: BootSlotError) -> BootSlotError {
        let mut state = self.state();
        state.history.refused = Some(RefusedImage { image: image.identity(), reason: error.to_string() });
        if let Err(saving) = state.history.save(&self.data_directory) {
            tracing::warn!(%saving, "the refusal of an image could not be kept");
        }
        error
    }

    fn change_environment(&self, change: impl FnOnce(&mut GrubEnvironment)) -> Result<(), BootSlotError> {
        let mut state = self.state();
        let mut environment = state.environment;
        change(&mut environment);
        write_environment(&self.layout.environment(), environment).map_err(write_failure)?;
        state.environment = environment;
        Ok(())
    }

    fn change_history(&self, change: impl FnOnce(&mut BootHistory)) -> Result<(), BootSlotError> {
        let mut state = self.state();
        let mut history = state.history.clone();
        change(&mut history);
        history.save(&self.data_directory).map_err(write_failure)?;
        state.history = history;
        Ok(())
    }
}

fn install_bundle(
    layout: &EspLayout,
    slot: BootSlot,
    bundle: &Path,
    image: &NodeImage,
) -> Result<(), BootSlotError> {
    let (directory, incoming) = (layout.slot_directory(slot), layout.incoming_directory(slot));
    for stale in [&directory, &incoming] {
        if stale.exists() {
            std::fs::remove_dir_all(stale).map_err(write_failure)?;
        }
    }
    let files = extract(bundle, &incoming).map_err(|error| unpack_failure(&error))?;
    std::fs::rename(&incoming, &directory).map_err(write_failure)?;
    let manifest = serde_json::to_vec_pretty(image).map_err(write_failure)?;
    write_durably(&layout.manifest(slot), &manifest).map_err(write_failure)?;
    make_durable(layout).map_err(write_failure)?;
    tracing::info!(slot = slot.letter(), files, image = %image.identity(), "the inactive boot slot holds the image");
    Ok(())
}

fn write_durably(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = std::fs::File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

pub fn refresh_boot_loader_configuration(layout: &EspLayout, booted: BootSlot) -> io::Result<bool> {
    let Ok(shipped) = std::fs::read(layout.shipped_boot_loader_configuration(booted)) else {
        return Ok(false);
    };
    let installed = layout.boot_loader_configuration();
    if std::fs::read(&installed).ok().as_deref() == Some(shipped.as_slice()) {
        return Ok(false);
    }
    let replacement = installed.with_extension("cfg.new");
    write_durably(&replacement, &shipped)?;
    std::fs::rename(&replacement, &installed)?;
    if let Some(directory) = installed.parent() {
        std::fs::File::open(directory)?.sync_all()?;
    }
    rustix::fs::syncfs(&std::fs::File::open(layout.root())?)?;
    Ok(true)
}

fn make_durable(layout: &EspLayout) -> io::Result<()> {
    for slot in [BootSlot::First, BootSlot::Second] {
        let directory = layout.slot_directory(slot);
        if directory.exists() {
            std::fs::File::open(directory)?.sync_all()?;
        }
    }
    let root = std::fs::File::open(layout.root())?;
    root.sync_all()?;
    rustix::fs::syncfs(&root)?;
    Ok(())
}

#[async_trait::async_trait]
impl BootSlots for EspBootSlots {
    fn report(&self) -> BootReport {
        let state = self.state();
        BootReport {
            booted_slot: self.booted,
            default_slot: state.environment.default_slot,
            booted_image: state.image(self.booted).map(NodeImage::identity),
            inactive_image: state.image(self.booted.other()).map(NodeImage::identity),
            fallen_back_from: state.history.fallen_back_from.clone(),
            refused: state.history.refused.clone(),
        }
    }

    async fn write_inactive_slot(&self, image: &NodeImage) -> Result<(), BootSlotError> {
        if let Err(error) = self.keys.verify(image) {
            return Err(self.remember_refusal(image, error.into()));
        }
        let inactive = self.booted.other();
        self.state().set_image(inactive, None);
        let bundle = self.data_directory.join(DOWNLOAD_FILE);
        let downloaded = download(&self.http, image, &bundle).await;
        if let Err(error) = downloaded {
            let _ = tokio::fs::remove_file(&bundle).await;
            return Err(if error.is_permanent() { self.remember_refusal(image, error) } else { error });
        }
        let installed = {
            let (layout, image, bundle) = (self.layout.clone(), image.clone(), bundle.clone());
            tokio::task::spawn_blocking(move || install_bundle(&layout, inactive, &bundle, &image))
                .await
                .map_err(write_failure)?
        };
        let _ = tokio::fs::remove_file(&bundle).await;
        if let Err(error) = installed {
            return Err(if error.is_permanent() { self.remember_refusal(image, error) } else { error });
        }
        self.state().set_image(inactive, Some(image.clone()));
        Ok(())
    }

    async fn boot_inactive_slot_next(&self) -> Result<(), BootSlotError> {
        let inactive = self.booted.other();
        let image = self
            .state()
            .image(inactive)
            .map(NodeImage::identity)
            .ok_or_else(|| BootSlotError::Write(String::from("the inactive slot holds no image")))?;
        self.change_history(|history| history.begin_trial(inactive, image))?;
        self.change_environment(|environment| environment.next_slot = Some(inactive))
    }

    async fn confirm_booted_slot(&self) -> Result<(), BootSlotError> {
        let booted = self.booted;
        self.change_environment(|environment| {
            environment.default_slot = booted;
            environment.next_slot = None;
        })?;
        self.change_history(BootHistory::confirm_trial)?;
        if refresh_boot_loader_configuration(&self.layout, booted).map_err(write_failure)? {
            tracing::info!(
                slot = booted.letter(),
                "the boot loader now uses the configuration of the confirmed image"
            );
        }
        Ok(())
    }

    async fn abandon_trial(&self) -> Result<(), BootSlotError> {
        self.change_history(BootHistory::abandon_trial)
    }

    async fn reboot(&self) -> Result<(), BootSlotError> {
        self.restart.restart().map_err(|error| BootSlotError::Reboot(error.to_string()))
    }
}

#[cfg(test)]
mod boot_loader_tests {
    use super::*;

    #[test]
    fn the_confirmed_image_brings_its_boot_loader_configuration() {
        let esp = tempfile::tempdir().unwrap();
        let layout = EspLayout::new(esp.path());
        std::fs::create_dir_all(layout.boot_loader_configuration().parent().unwrap()).unwrap();
        std::fs::create_dir_all(layout.slot_directory(BootSlot::Second)).unwrap();
        std::fs::write(layout.boot_loader_configuration(), "old").unwrap();
        assert!(!refresh_boot_loader_configuration(&layout, BootSlot::Second).unwrap());
        std::fs::write(layout.shipped_boot_loader_configuration(BootSlot::Second), "new").unwrap();
        assert!(refresh_boot_loader_configuration(&layout, BootSlot::Second).unwrap());
        assert_eq!(std::fs::read_to_string(layout.boot_loader_configuration()).unwrap(), "new");
        assert!(!refresh_boot_loader_configuration(&layout, BootSlot::Second).unwrap());
    }
}

#[cfg(test)]
mod unpack_tests {
    use super::*;

    #[derive(Debug)]
    struct Wrapped(io::Error);

    impl std::fmt::Display for Wrapped {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("failed to unpack")
        }
    }

    impl std::error::Error for Wrapped {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.0)
        }
    }

    #[test]
    fn a_full_boot_partition_is_a_write_failure_with_its_cause() {
        let full = io::Error::from_raw_os_error(28);
        let wrapped = io::Error::new(full.kind(), Wrapped(full));
        let BootSlotError::Write(description) = unpack_failure(&wrapped) else {
            panic!("a full partition was taken for a bad image");
        };
        assert!(description.starts_with("failed to unpack: "), "{description}");
        assert!(description.contains("No space left on device"), "{description}");
    }

    #[test]
    fn a_malformed_bundle_is_still_a_mismatch() {
        assert!(matches!(unpack_failure(&io::Error::other("not a tar")), BootSlotError::Mismatch(_)));
    }
}
