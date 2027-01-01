//! Naming the files a burn is at, for `--each`.

use std::collections::BTreeSet;
use std::path::PathBuf;

use libpyro::image::Placed;

use crate::read::printable;

/// The files of the image being burned, and what has been said of them.
pub struct Names {
    /// By sector.
    files: Vec<Placed>,
    /// The sector of the disc the image starts at.
    start: u32,
    said: Option<usize>,
    failed: BTreeSet<PathBuf>,
    /// A bad place with no file on it has been told, by kind.
    structure: BTreeSet<&'static str>,
}

impl Names {
    pub fn new(mut files: Vec<Placed>) -> Names {
        files.sort_by_key(|file| file.sector);
        Names {
            files,
            start: 0,
            said: None,
            failed: BTreeSet::new(),
            structure: BTreeSet::new(),
        }
    }

    /// The disc, from sector `start` on, is now read back: from the first
    /// file again.
    pub fn read_back(&mut self, start: u32) {
        self.start = start;
        self.said = None;
    }

    /// The line to print when `done` sectors of the image have gone by: the
    /// file of the last one, if it is another than the last one told.
    pub fn at(&mut self, done: u32) -> Option<String> {
        let sector = done.checked_sub(1)?;
        let index = self.files.partition_point(|file| file.sector <= sector);
        let index = index.checked_sub(1)?;
        let file = &self.files[index];
        if sector - file.sector >= file.sectors || self.said == Some(index) {
            return None;
        }
        self.said = Some(index);
        Some(format!("\nfile: {}\n", printable(&file.path)))
    }

    /// The lines to print for `count` bad sectors from `first` of the disc on:
    /// each file on them, once. Read but not as sent if `different`.
    pub fn failed(&mut self, first: u32, count: u32, different: bool) -> String {
        let kind = if different { "differs" } else { "unreadable" };
        if self.files.is_empty() {
            return format!("\n{kind} sectors {first} {count}\n");
        }
        let from = first.saturating_sub(self.start);
        let to = from.saturating_add(count);
        let on_them: Vec<&Placed> = self
            .files
            .iter()
            .filter(|file| file.sector < to && from < file.sector.saturating_add(file.sectors))
            .collect();
        if on_them.is_empty() {
            // The directories, or space that holds nothing.
            let told = !self.structure.insert(kind);
            return if told {
                String::new()
            } else {
                format!("\n{kind} structure\n")
            };
        }
        on_them
            .into_iter()
            .filter(|file| self.failed.insert(file.path.clone()))
            .map(|file| format!("\n{kind}: {}\n", printable(&file.path)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> Names {
        let file = |sector, sectors, path: &str| Placed {
            sector,
            sectors,
            path: path.into(),
        };
        Names::new(vec![file(50, 10, "b\tc"), file(20, 30, "a")])
    }

    #[test]
    fn a_file_is_named_once_as_the_burn_reaches_it() {
        let mut names = names();
        assert_eq!(names.at(0), None);
        assert_eq!(names.at(20), None); // sectors 0 to 19 hold no file
        assert_eq!(names.at(21), Some("\nfile: a\n".into()));
        assert_eq!(names.at(50), None);
        assert_eq!(names.at(51), Some("\nfile: b?c\n".into()));
        assert_eq!(names.at(100), None);
        names.read_back(0);
        assert_eq!(names.at(51), Some("\nfile: b?c\n".into()));
    }

    #[test]
    fn with_no_files_to_name_the_bad_sectors_are_told() {
        let mut names = Names::new(Vec::new());
        assert_eq!(names.at(20), None);
        assert_eq!(names.failed(32, 16, false), "\nunreadable sectors 32 16\n");
        assert_eq!(names.failed(64, 16, true), "\ndiffers sectors 64 16\n");
    }

    #[test]
    fn the_files_on_bad_sectors_are_named_once() {
        let mut names = names();
        names.read_back(1000);
        // Across the end of the one and the start of the other.
        assert_eq!(
            names.failed(1048, 4, false),
            "\nunreadable: a\n\nunreadable: b?c\n"
        );
        assert_eq!(names.failed(1052, 4, false), "");
        assert_eq!(names.failed(1000, 16, true), "\ndiffers structure\n");
        assert_eq!(names.failed(1016, 4, true), "");
    }
}
