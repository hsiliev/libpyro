//! `SG_IO` transport for `/dev/sr*`.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;

use crate::scsi::{Data, ScsiError, Sense, Transport};

const SG_IO: libc::Ioctl = 0x2285;
const SG_DXFER_NONE: libc::c_int = -1;
const SG_DXFER_TO_DEV: libc::c_int = -2;
const SG_DXFER_FROM_DEV: libc::c_int = -3;
const DRIVER_SENSE: u16 = 0x08;

/// `sg_io_hdr_t` from `<scsi/sg.h>`.
#[repr(C)]
struct SgIoHdr {
    interface_id: libc::c_int,
    dxfer_direction: libc::c_int,
    cmd_len: u8,
    mx_sb_len: u8,
    iovec_count: u16,
    dxfer_len: u32,
    dxferp: *mut libc::c_void,
    cmdp: *const u8,
    sbp: *mut u8,
    timeout: u32,
    flags: u32,
    pack_id: libc::c_int,
    usr_ptr: *mut libc::c_void,
    status: u8,
    masked_status: u8,
    msg_status: u8,
    sb_len_wr: u8,
    host_status: u16,
    driver_status: u16,
    resid: libc::c_int,
    duration: u32,
    info: u32,
}

pub struct SgDevice {
    file: File,
}

impl SgDevice {
    /// Opens a drive. With `exclusive` the open fails while the disc is mounted
    /// or another program holds the drive, which is required before writing.
    pub fn open(path: &Path, exclusive: bool) -> io::Result<SgDevice> {
        let mut flags = libc::O_NONBLOCK;
        if exclusive {
            flags |= libc::O_EXCL;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(flags)
            .open(path)?;
        Ok(SgDevice { file })
    }
}

/// Whether the statuses of a finished command mean that it failed.
fn failed(status: u8, host: u16, driver: u16, sense: Option<Sense>) -> bool {
    // Sense keys 0 and 1 (recovered error) mean the command did succeed.
    let recovered = sense.is_some_and(|s| s.key <= 1);
    let reported = status != 0 || host != 0 || driver & !DRIVER_SENSE != 0;
    reported && !recovered
}

/// Direction, buffer and length of the data phase.
fn transfer(data: Data<'_>) -> (libc::c_int, *mut u8, usize) {
    match data {
        Data::None => (SG_DXFER_NONE, std::ptr::null_mut(), 0),
        Data::In(b) => (SG_DXFER_FROM_DEV, b.as_mut_ptr(), b.len()),
        // The kernel only reads the buffer for this direction.
        Data::Out(b) => (SG_DXFER_TO_DEV, b.as_ptr().cast_mut(), b.len()),
    }
}

impl Transport for SgDevice {
    fn execute(
        &mut self,
        cdb: &[u8],
        data: Data<'_>,
        timeout: Duration,
    ) -> Result<usize, ScsiError> {
        let opcode = cdb.first().copied().unwrap_or(0);
        let fail = |sense, detail: String| ScsiError {
            opcode,
            sense,
            detail,
        };
        let (direction, ptr, len) = transfer(data);
        let mut sense = [0u8; 64];
        // SAFETY: an all-zero sg_io_hdr is valid; every pointer set below
        // outlives the ioctl, and the lengths match the buffers.
        let mut hdr: SgIoHdr = unsafe { std::mem::zeroed() };
        hdr.interface_id = libc::c_int::from(b'S');
        hdr.dxfer_direction = direction;
        hdr.cmd_len = cdb.len() as u8;
        hdr.mx_sb_len = sense.len() as u8;
        hdr.dxfer_len = u32::try_from(len).map_err(|_| fail(None, "transfer too large".into()))?;
        hdr.dxferp = ptr.cast();
        hdr.cmdp = cdb.as_ptr();
        hdr.sbp = sense.as_mut_ptr();
        hdr.timeout = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
        // SAFETY: the descriptor is open and hdr is a valid sg_io_hdr.
        let r = unsafe { libc::ioctl(self.file.as_raw_fd(), SG_IO, &mut hdr) };
        if r < 0 {
            return Err(fail(None, io::Error::last_os_error().to_string()));
        }
        let parsed = Sense::parse(&sense[..usize::from(hdr.sb_len_wr).min(sense.len())]);
        if failed(hdr.status, hdr.host_status, hdr.driver_status, parsed) {
            return Err(fail(
                parsed,
                format!(
                    "status {:#x}, host {:#x}, driver {:#x}",
                    hdr.status, hdr.host_status, hdr.driver_status
                ),
            ));
        }
        Ok(len.saturating_sub(usize::try_from(hdr.resid).unwrap_or(0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_and_sense_decide_failure() {
        let medium = Some(Sense::new(3, 0x0c, 0));
        let recovered = Some(Sense::new(1, 0x17, 0));
        assert!(!failed(0, 0, 0, None));
        assert!(!failed(0, 0, DRIVER_SENSE, None));
        assert!(failed(2, 0, DRIVER_SENSE, medium));
        assert!(!failed(2, 0, DRIVER_SENSE, recovered));
        assert!(failed(0, 7, 0, None));
        assert!(failed(0, 0, 6, None));
    }

    #[test]
    fn the_data_phase_matches_the_buffer() {
        let mut buffer = [0u8; 4];
        assert_eq!(transfer(Data::None).0, SG_DXFER_NONE);
        assert_eq!(transfer(Data::In(&mut buffer)).0, SG_DXFER_FROM_DEV);
        let (direction, _, len) = transfer(Data::Out(&buffer));
        assert_eq!((direction, len), (SG_DXFER_TO_DEV, 4));
    }

    #[test]
    fn a_file_refuses_sg_io() {
        let mut device = SgDevice::open(Path::new("/dev/null"), false).unwrap();
        let error = device
            .execute(&[0; 6], Data::None, Duration::from_secs(1))
            .unwrap_err();
        assert!(error.sense.is_none() && !error.detail.is_empty());
    }

    #[test]
    fn opening_needs_write_access() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!("libpyro-ro-{}", std::process::id()));
        std::fs::write(&path, b"").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
        let read_only = SgDevice::open(&path, false).map(|_| ());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o200)).unwrap();
        let write_only = SgDevice::open(&path, false).map(|_| ());
        std::fs::remove_file(&path).unwrap();
        // SAFETY: geteuid has no preconditions. Root may open anything.
        if unsafe { libc::geteuid() } != 0 {
            assert!(read_only.is_err() && write_only.is_err());
        }
        assert_eq!(transfer(Data::None).2, 0);
    }
}
