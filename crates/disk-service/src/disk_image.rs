use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::FileExt;
use std::path::Path;

const MAGIC: [u8; 4] = *b"QFI\xfb";
const OFFSET_MASK: u64 = 0x00ff_ffff_ffff_fe00;
const COMPRESSED: u64 = 1 << 62;
const READS_AS_ZERO: u64 = 1;
const UNSUPPORTED_INCOMPATIBLE_FEATURES: u64 = !0b11;
const SECTOR_BYTES: u64 = 512;

#[derive(Debug, thiserror::Error)]
pub enum ImageError {
    #[error("the image cannot be read: {0}")]
    Io(#[from] io::Error),
    #[error("the image uses a qcow2 feature Amafu cannot read: {0}")]
    Unsupported(&'static str),
    #[error("the image is damaged: {0}")]
    Damaged(&'static str),
}

pub enum DiskImage {
    Raw { file: File, size: u64 },
    Qcow2(Qcow2),
}

pub struct Qcow2 {
    file: File,
    size: u64,
    cluster_bits: u32,
    l1: Vec<u64>,
}

fn big_endian_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn big_endian_u64(bytes: &[u8], at: usize) -> u64 {
    let mut array = [0_u8; 8];
    array.copy_from_slice(&bytes[at..at + 8]);
    u64::from_be_bytes(array)
}

impl DiskImage {
    pub fn open(path: &Path) -> Result<Self, ImageError> {
        let mut file = File::open(path)?;
        let mut header = vec![0_u8; 104];
        let read = file.read(&mut header)?;
        if read < 72 || header[..4] != MAGIC {
            let size = file.metadata()?.len();
            return Ok(Self::Raw { file, size });
        }
        let version = big_endian_u32(&header, 4);
        if big_endian_u64(&header, 8) != 0 {
            return Err(ImageError::Unsupported("a backing file"));
        }
        if big_endian_u32(&header, 32) != 0 {
            return Err(ImageError::Unsupported("encryption"));
        }
        if version >= 3 && read >= 80 && big_endian_u64(&header, 72) & UNSUPPORTED_INCOMPATIBLE_FEATURES != 0
        {
            return Err(ImageError::Unsupported("an incompatible feature such as extended L2 entries"));
        }
        let cluster_bits = big_endian_u32(&header, 20);
        if !(9..=21).contains(&cluster_bits) {
            return Err(ImageError::Damaged("its cluster size is out of range"));
        }
        let size = big_endian_u64(&header, 24);
        let l1_entries = usize::try_from(big_endian_u32(&header, 36)).unwrap_or(usize::MAX);
        let l1_offset = big_endian_u64(&header, 40);
        let mut table =
            vec![0_u8; l1_entries.checked_mul(8).ok_or(ImageError::Damaged("its L1 table is too large"))?];
        file.read_exact_at(&mut table, l1_offset)?;
        let l1 = table.chunks(8).map(|entry| big_endian_u64(entry, 0)).collect();
        Ok(Self::Qcow2(Qcow2 { file, size, cluster_bits, l1 }))
    }

    #[must_use]
    pub fn size(&self) -> u64 {
        match self {
            Self::Raw { size, .. } => *size,
            Self::Qcow2(image) => image.size,
        }
    }

    pub fn read_at(&self, buffer: &mut [u8], offset: u64) -> Result<(), ImageError> {
        match self {
            Self::Raw { file, size } => {
                buffer.fill(0);
                let available = size.saturating_sub(offset).min(buffer.len() as u64);
                let available = usize::try_from(available).unwrap_or_default();
                file.read_exact_at(&mut buffer[..available], offset)?;
                Ok(())
            }
            Self::Qcow2(image) => image.read_at(buffer, offset),
        }
    }
}

impl Qcow2 {
    fn cluster_bytes(&self) -> u64 {
        1 << self.cluster_bits
    }

    fn l2_entry(&self, guest_cluster: u64) -> Result<u64, ImageError> {
        let entries_per_table = self.cluster_bytes() / 8;
        let l1_index = usize::try_from(guest_cluster / entries_per_table).unwrap_or(usize::MAX);
        let Some(l1_entry) = self.l1.get(l1_index) else {
            return Ok(0);
        };
        let table = l1_entry & OFFSET_MASK;
        if table == 0 {
            return Ok(0);
        }
        let mut entry = [0_u8; 8];
        self.file.read_exact_at(&mut entry, table + (guest_cluster % entries_per_table) * 8)?;
        Ok(u64::from_be_bytes(entry))
    }

    fn read_cluster(&self, guest_cluster: u64, cluster: &mut [u8]) -> Result<(), ImageError> {
        let entry = self.l2_entry(guest_cluster)?;
        if entry & COMPRESSED != 0 {
            let offset_bits = 62 - (self.cluster_bits - 8);
            let host_offset = entry & ((1 << offset_bits) - 1);
            let sectors = ((entry & !COMPRESSED) >> offset_bits) + 1;
            let first_sector_end = (host_offset | (SECTOR_BYTES - 1)) + 1;
            let length = first_sector_end - host_offset + (sectors - 1) * SECTOR_BYTES;
            let mut compressed = vec![0_u8; usize::try_from(length).unwrap_or_default()];
            let read = self.file.read_at(&mut compressed, host_offset)?;
            compressed.truncate(read);
            let mut inflater = flate2::read::DeflateDecoder::new(compressed.as_slice());
            inflater
                .read_exact(cluster)
                .map_err(|_| ImageError::Damaged("a compressed cluster does not inflate"))?;
            return Ok(());
        }
        let host_offset = entry & OFFSET_MASK;
        if host_offset == 0 || entry & READS_AS_ZERO != 0 {
            cluster.fill(0);
            return Ok(());
        }
        self.file.read_exact_at(cluster, host_offset)?;
        Ok(())
    }

    fn read_at(&self, buffer: &mut [u8], offset: u64) -> Result<(), ImageError> {
        let cluster_bytes = self.cluster_bytes();
        let mut cluster = vec![0_u8; usize::try_from(cluster_bytes).unwrap_or_default()];
        let mut done = 0;
        while done < buffer.len() {
            let position = offset + done as u64;
            let guest_cluster = position / cluster_bytes;
            let within = usize::try_from(position % cluster_bytes).unwrap_or_default();
            let length = (cluster.len() - within).min(buffer.len() - done);
            if position >= self.size {
                buffer[done..].fill(0);
                return Ok(());
            }
            self.read_cluster(guest_cluster, &mut cluster)?;
            buffer[done..done + length].copy_from_slice(&cluster[within..within + length]);
            done += length;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn qcow2_with(clusters: &[(u64, Option<Vec<u8>>, bool)], size: u64) -> tempfile::NamedTempFile {
        let cluster_bits = 16_u32;
        let cluster_bytes = 1_u64 << cluster_bits;
        let mut image = vec![0_u8; usize::try_from(cluster_bytes * 3).unwrap()];
        image[..4].copy_from_slice(&MAGIC);
        image[4..8].copy_from_slice(&3_u32.to_be_bytes());
        image[20..24].copy_from_slice(&cluster_bits.to_be_bytes());
        image[24..32].copy_from_slice(&size.to_be_bytes());
        image[36..40].copy_from_slice(&1_u32.to_be_bytes());
        image[40..48].copy_from_slice(&cluster_bytes.to_be_bytes());
        let l2 = cluster_bytes * 2;
        image[usize::try_from(cluster_bytes).unwrap()..usize::try_from(cluster_bytes).unwrap() + 8]
            .copy_from_slice(&l2.to_be_bytes());
        for (guest_cluster, data, compress) in clusters {
            let host = image.len() as u64;
            let entry = match (data, compress) {
                (None, _) => READS_AS_ZERO,
                (Some(data), false) => {
                    image.extend_from_slice(data);
                    host
                }
                (Some(data), true) => {
                    let mut encoder =
                        flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
                    encoder.write_all(data).unwrap();
                    let packed = encoder.finish().unwrap();
                    let sectors = (packed.len() as u64).div_ceil(SECTOR_BYTES);
                    image.extend_from_slice(&packed);
                    image.resize(
                        image.len() + usize::try_from(sectors * SECTOR_BYTES).unwrap() - packed.len(),
                        0,
                    );
                    let offset_bits = 62 - (cluster_bits - 8);
                    COMPRESSED | ((sectors - 1) << offset_bits) | host
                }
            };
            let at = usize::try_from(l2 + guest_cluster * 8).unwrap();
            image[at..at + 8].copy_from_slice(&entry.to_be_bytes());
        }
        let file = tempfile::NamedTempFile::new().unwrap();
        file.as_file().write_all_at(&image, 0).unwrap();
        file
    }

    #[test]
    fn plain_compressed_zero_and_missing_clusters_read_back() {
        let cluster = 1_usize << 16;
        let plain = vec![7_u8; cluster];
        let compressed: Vec<u8> = (0..cluster).map(|index| u8::try_from(index % 251).unwrap()).collect();
        let file = qcow2_with(
            &[(0, Some(plain.clone()), false), (1, Some(compressed.clone()), true), (2, None, false)],
            8 << 16,
        );
        let image = DiskImage::open(file.path()).unwrap();
        assert_eq!(image.size(), 8 << 16);
        let mut buffer = vec![1_u8; 4 * cluster];
        image.read_at(&mut buffer, 0).unwrap();
        assert_eq!(&buffer[..cluster], plain.as_slice());
        assert_eq!(&buffer[cluster..2 * cluster], compressed.as_slice());
        assert!(buffer[2 * cluster..].iter().all(|byte| *byte == 0));
        let mut straddling = vec![0_u8; 100];
        image.read_at(&mut straddling, cluster as u64 - 50).unwrap();
        assert_eq!(&straddling[..50], &plain[..50]);
        assert_eq!(&straddling[50..], &compressed[..50]);
    }

    #[test]
    fn a_raw_image_reads_as_itself_and_zeros_past_its_end() {
        let file = tempfile::NamedTempFile::new().unwrap();
        file.as_file().write_all_at(&[9_u8; 1000], 0).unwrap();
        let image = DiskImage::open(file.path()).unwrap();
        let mut buffer = vec![1_u8; 2000];
        image.read_at(&mut buffer, 0).unwrap();
        assert!(buffer[..1000].iter().all(|byte| *byte == 9));
        assert!(buffer[1000..].iter().all(|byte| *byte == 0));
    }

    #[test]
    fn an_image_with_a_backing_file_is_refused() {
        let file = qcow2_with(&[], 1 << 20);
        file.as_file().write_all_at(&4096_u64.to_be_bytes(), 8).unwrap();
        assert!(matches!(DiskImage::open(file.path()), Err(ImageError::Unsupported(_))));
    }
}
