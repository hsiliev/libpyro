//! El Torito: what makes a disc bootable. A record among the volume
//! descriptors points at a catalog, which names the boot files.

use std::path::PathBuf;

use crate::SECTOR;

/// The files of the image a computer boots from.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Boot {
    /// Started by a BIOS, without disk emulation; a path in the image.
    pub bios: Option<String>,
    /// Started by UEFI: a FAT image holding the EFI loader.
    pub efi: Option<String>,
    /// Write into the BIOS file where it ended up, as isolinux and GRUB
    /// expect.
    pub info_table: bool,
    /// Also make the image bootable from a USB stick.
    pub mbr: Option<Mbr>,
}

/// The boot code of a hybrid image, which its user supplies.
#[derive(Debug, Clone, PartialEq)]
pub struct Mbr {
    pub code: PathBuf,
    pub style: MbrStyle,
}

/// Which loader the code is from: they expect different addresses.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MbrStyle {
    /// ISOLINUX's `isohdpfx.bin`.
    Isolinux,
    /// GRUB's `boot_hybrid.img`.
    Grub,
}

/// Bytes of boot code before the address of the BIOS file.
pub(super) const MBR_CODE: usize = 432;
/// The partition types of an isohybrid image and of EFI.
const ISO_PARTITION: u8 = 0x17;
const EFI_PARTITION: u8 = 0xef;
/// A head, sector and cylinder address too large to give.
const BEYOND_CHS: [u8; 3] = [0xfe, 0xff, 0xff];

/// A primary partition, in sectors of 512 bytes.
fn partition(status: u8, kind: u8, first: u32, count: u32) -> [u8; 16] {
    let mut p = [0; 16];
    p[0] = status;
    // The first sector of the disk has an address of its own: 0/0/1.
    p[1..4].copy_from_slice(&if first == 0 { [0, 1, 0] } else { BEYOND_CHS });
    p[4] = kind;
    p[5..8].copy_from_slice(&BEYOND_CHS);
    p[8..12].copy_from_slice(&first.to_le_bytes());
    p[12..].copy_from_slice(&count.to_le_bytes());
    p
}

/// The first 512 bytes of a hybrid image of `length` sectors of 512 bytes:
/// the code, where the BIOS file is, and the partitions. `bios` is in image
/// sectors; `efi` is the EFI file's first image sector and its size in bytes.
pub(super) fn mbr(
    code: &[u8; MBR_CODE],
    style: MbrStyle,
    id: u32,
    length: u32,
    bios: u32,
    efi: Option<(u32, u64)>,
) -> [u8; 512] {
    let mut m = [0; 512];
    m[..MBR_CODE].copy_from_slice(code);
    // GRUB's code loads from past the first 2048 bytes of its file.
    let extra = match style {
        MbrStyle::Isolinux => 0,
        MbrStyle::Grub => 4,
    };
    m[432..440].copy_from_slice(&(u64::from(bios) * 4 + extra).to_le_bytes());
    m[440..444].copy_from_slice(&id.to_le_bytes());
    m[446..462].copy_from_slice(&partition(0x80, ISO_PARTITION, 0, length));
    if let Some((sector, size)) = efi {
        let count = u32::try_from(size.div_ceil(512)).unwrap_or(u32::MAX);
        m[462..478].copy_from_slice(&partition(0, EFI_PARTITION, sector * 4, count));
    }
    m[510..].copy_from_slice(&[0x55, 0xaa]);
    m
}

impl Boot {
    pub fn wanted(&self) -> bool {
        self.bios.is_some() || self.efi.is_some()
    }
}

const PC: u8 = 0;
const EFI: u8 = 0xef;

/// One boot file as the catalog names it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Entry {
    pub platform: u8,
    /// Sectors of 512 bytes the firmware loads.
    pub load: u16,
    pub sector: u32,
}

impl Entry {
    /// An entry for a BIOS file of `size` bytes, or None if it is too large
    /// to be loaded whole. A loader with a boot info table loads itself.
    pub(super) fn bios(size: u64, info_table: bool, sector: u32) -> Option<Entry> {
        let load = if info_table {
            4
        } else {
            u16::try_from(size.div_ceil(512)).ok()?
        };
        Some(Entry {
            platform: PC,
            load,
            sector,
        })
    }

    /// A load count of 1 tells UEFI to take all that follows.
    pub(super) fn efi(size: u64, sector: u32) -> Entry {
        Entry {
            platform: EFI,
            load: u16::try_from(size.div_ceil(512)).unwrap_or(1),
            sector,
        }
    }

    fn bytes(self) -> [u8; 32] {
        let mut e = [0; 32];
        e[0] = 0x88; // bootable
        e[6..8].copy_from_slice(&self.load.to_le_bytes());
        e[8..12].copy_from_slice(&self.sector.to_le_bytes());
        e
    }
}

/// The boot record volume descriptor, pointing at the catalog's sector.
pub(super) fn record(catalog: u32) -> Vec<u8> {
    let mut d = vec![0; SECTOR];
    d[1..7].copy_from_slice(b"CD001\x01");
    d[7..30].copy_from_slice(b"EL TORITO SPECIFICATION");
    d[71..75].copy_from_slice(&catalog.to_le_bytes());
    d
}

/// The catalog of one or two entries: the first is the default, a second gets
/// a section for its platform.
pub(super) fn catalog(entries: &[Entry]) -> Vec<u8> {
    let mut c = vec![0; SECTOR];
    c[0] = 1;
    c[1] = entries.first().map_or(PC, |e| e.platform);
    c[30..32].copy_from_slice(&[0x55, 0xaa]);
    let sum = c[..32].chunks(2).fold(0u16, |s, w| {
        s.wrapping_add(u16::from_le_bytes([w[0], w[1]]))
    });
    c[28..30].copy_from_slice(&sum.wrapping_neg().to_le_bytes());
    let mut at = 32;
    for (n, entry) in entries.iter().enumerate() {
        if n > 0 {
            c[at] = 0x91; // the last section
            c[at + 1] = entry.platform;
            c[at + 2] = 1;
            at += 32;
        }
        c[at..at + 32].copy_from_slice(&entry.bytes());
        at += 32;
    }
    c
}

/// The bytes that go at offset 8 of a loader that lies at `sector` of a
/// session whose primary descriptor is at `primary`.
pub(super) fn info_table(loader: &[u8], primary: u32, sector: u32) -> Vec<u8> {
    let sum = loader
        .get(64..)
        .unwrap_or(&[])
        .chunks(4)
        .fold(0u32, |s, w| {
            let mut word = [0; 4];
            word[..w.len()].copy_from_slice(w);
            s.wrapping_add(u32::from_le_bytes(word))
        });
    let fields = [primary, sector, loader.len() as u32, sum];
    let mut table: Vec<u8> = fields.iter().flat_map(|f| f.to_le_bytes()).collect();
    table.resize(56, 0);
    table
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_catalog_lists_the_second_platform_in_a_section() {
        let bios = Entry::bios(3000, false, 20).unwrap();
        let efi = Entry::efi(1 << 30, 30);
        let c = catalog(&[bios, efi]);
        let mut first = [0; 32];
        (first[0], first[6], first[8]) = (0x88, 6, 20);
        assert_eq!(c[32..64], first);
        assert_eq!(c[64..68], [0x91, EFI, 1, 0]);
        // Too large to count: one, which means all that follows.
        assert_eq!(c[96..108], [0x88, 0, 0, 0, 0, 0, 1, 0, 30, 0, 0, 0]);
    }

    #[test]
    fn a_loader_of_any_length_is_summed_in_words() {
        let mut loader = vec![0; 64];
        loader.extend([1, 0, 0, 0, 2]);
        let table = info_table(&loader, 16, 40);
        assert_eq!(
            table[..16],
            [16, 0, 0, 0, 40, 0, 0, 0, 69, 0, 0, 0, 3, 0, 0, 0]
        );
        assert_eq!(table[16..], [0; 40]);
    }
}
