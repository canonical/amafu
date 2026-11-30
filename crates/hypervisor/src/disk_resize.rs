use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::UnixStream;

use crate::sending::read_response;
use crate::vmm_api;

const VM_INFO: &str = "/api/v1/vm.info";
const RESIZE_DISK: &str = "/api/v1/vm.resize-disk";
const API_TIMEOUT: Duration = Duration::from_secs(15);

async fn exchange(socket: &Path, request: String) -> io::Result<vmm_api::Response> {
    let exchange = async {
        let mut stream = UnixStream::connect(socket).await?;
        stream.write_all(request.as_bytes()).await?;
        read_response(&mut stream).await
    };
    let response = tokio::time::timeout(API_TIMEOUT, exchange)
        .await
        .map_err(|_| io::Error::other("the VMM did not answer its API in time"))??;
    if response.is_success() {
        Ok(response)
    } else {
        Err(io::Error::other(format!("the VMM refused ({}): {}", response.status, response.body)))
    }
}

#[must_use]
pub fn disk_id_for(description: &Value, device: &Path, resolve: impl Fn(&Path) -> PathBuf) -> Option<String> {
    let wanted = resolve(device);
    description.pointer("/config/disks")?.as_array()?.iter().find_map(|disk| {
        let path = Path::new(disk.get("path")?.as_str()?);
        (resolve(path) == wanted).then(|| disk.get("id")?.as_str().map(str::to_owned)).flatten()
    })
}

fn resolved(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

pub async fn resize(socket: &Path, device: &Path, size_bytes: u64) -> io::Result<()> {
    let answer = exchange(socket, vmm_api::get_request(VM_INFO)).await?;
    let description: Value = serde_json::from_str(&answer.body).map_err(io::Error::other)?;
    let id = disk_id_for(&description, device, resolved)
        .ok_or_else(|| io::Error::other(format!("the VM has no disk backed by {}", device.display())))?;
    let body = json!({"id": id, "desired_size": size_bytes}).to_string();
    exchange(socket, vmm_api::put_request(RESIZE_DISK, &body)).await.map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disk_is_found_by_the_device_its_link_points_to() {
        let description = json!({"config": {"disks": [
            {"id": "_disk0", "path": "/run/vm/disks/0"},
            {"id": "_disk3", "path": "/run/vm/disks/1"},
        ]}});
        let resolve = |path: &Path| match path.to_str() {
            Some("/run/vm/disks/1") => PathBuf::from("/dev/ublkb2"),
            _ => path.to_path_buf(),
        };
        assert_eq!(
            disk_id_for(&description, Path::new("/dev/ublkb2"), resolve),
            Some(String::from("_disk3"))
        );
        assert_eq!(disk_id_for(&description, Path::new("/dev/ublkb9"), resolve), None);
    }
}
