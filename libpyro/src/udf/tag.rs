//! The 16-byte tag that starts every UDF descriptor.

/// CRC-16 with polynomial 1021h, as descriptor tags use it.
pub(crate) fn crc16(data: &[u8]) -> u16 {
    data.iter().fold(0, |crc, &byte| {
        (0..8).fold(crc ^ (u16::from(byte) << 8), |c, _| {
            (c << 1) ^ if c & 0x8000 != 0 { 0x1021 } else { 0 }
        })
    })
}

/// The sum of the tag's bytes other than the checksum itself.
fn checksum(tag: &[u8]) -> u8 {
    let skipped = tag[..16].iter().enumerate().filter(|b| b.0 != 4);
    skipped.fold(0, |sum, b| sum.wrapping_add(*b.1))
}

/// Fills the tag of a descriptor as UDF up to 1.50 has it.
#[cfg(test)]
pub(crate) fn seal(descriptor: &mut [u8], id: u16, location: u32) {
    seal_version(descriptor, id, location, 2);
}

/// Fills the tag of a descriptor: identifier, version, location and both
/// checksums over `descriptor`.
pub(crate) fn seal_version(descriptor: &mut [u8], id: u16, location: u32, version: u16) {
    let body = descriptor.len() - 16;
    let crc = crc16(&descriptor[16..]);
    let tag = &mut descriptor[..16];
    tag[..2].copy_from_slice(&id.to_le_bytes());
    tag[2..4].copy_from_slice(&version.to_le_bytes());
    tag[4..8].fill(0);
    tag[8..10].copy_from_slice(&crc.to_le_bytes());
    tag[10..12].copy_from_slice(&(body as u16).to_le_bytes());
    tag[12..16].copy_from_slice(&location.to_le_bytes());
    tag[4] = checksum(tag);
}

/// Says that a descriptor is now at `location`.
pub(crate) fn relocate(descriptor: &mut [u8], location: u32) {
    let tag = &mut descriptor[..16];
    tag[12..16].copy_from_slice(&location.to_le_bytes());
    tag[4] = checksum(tag);
}

/// The identifier of the descriptor at the start of `data`, if its tag and
/// content are intact.
pub(crate) fn check(data: &[u8]) -> Option<u16> {
    intact(data).filter(|&id| id != 0)
}

/// The same for the one kind of table whose identifier is zero.
pub(crate) fn intact(data: &[u8]) -> Option<u16> {
    let tag = data.get(..16)?;
    let field = |at| u16::from_le_bytes([tag[at], tag[at + 1]]);
    let body = data.get(16..16 + usize::from(field(10)))?;
    let intact = tag[4] == checksum(tag) && field(8) == crc16(body);
    intact.then(|| field(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_of_the_ecma_example() {
        // ECMA-167 7.2.6 gives 3299h for these bytes.
        assert_eq!(crc16(&[0x70, 0x6a, 0x77]), 0x3299);
    }

    #[test]
    fn a_sealed_descriptor_checks_and_damage_shows() {
        let mut d = vec![0; 64];
        d[40] = 7;
        seal(&mut d, 261, 9);
        assert_eq!((check(&d), d[12]), (Some(261), 9));
        for at in [0, 4, 12, 40] {
            let mut damaged = d.clone();
            damaged[at] ^= 1;
            assert_eq!(check(&damaged), None, "{at}");
        }
        assert_eq!(check(&d[..10]), None);
        assert_eq!(check(&[0; 64]), None);
    }
}
