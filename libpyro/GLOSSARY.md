# libpyro glossary

| Term | Meaning |
|---|---|
| Profile | The kind of disc in the drive, as MMC reports it |
| Family | How a profile is written: CD, DVD-, append-only, overwritable, read-only |
| Sector | 2048 bytes of data |
| Track, session | A sequential disc holds sessions, and each session holds tracks |
| Appendable | A disc that accepts a further session |
| Next address | Where the next write on a sequential disc starts |
| Overwritable | A disc rewritten in place: DVD+RW, DVD-RAM, DVD-RW restricted overwrite, BD-RE |
| Blank | To erase a CD-RW or DVD-RW |
| Format | To prepare an overwritable disc for writing |
| Track at once, disc at once, incremental | Write methods of CD and DVD- media |
| Finalize | To close a disc so that nothing can be appended |
| Block | The unit a disc is recorded in: 16 sectors for DVD, 32 for Blu-ray |
| Plan | What a burn will do, decided before the disc changes |
| Held-back start | The first 32 sectors of an overwritable disc, written last |
| Reload | Eject and load, so the drive reads the disc afresh |
| Simulated drive | The in-memory model of a drive used by tests |
| Extent | A run of sectors holding a file or directory in an image |
| Continuation area | Where Rock Ridge entries go when a directory record is full |
| Interrupted session | A last session that holds tracks and was never closed; appending to it would leave the unfinished data in front |
| Session at once | Writing a whole CD session in one pass from a cue sheet; audio CDs use it |
| Cue sheet | The list of track and pause addresses the drive is given before writing |
| Pause | The silence before a track; the first track always has two seconds |
| Sample offset | The number of samples by which a drive returns audio early or late |
| UDF | The file system of DVD and Blu-ray discs (ECMA-167, profiled by OSTA) |
| Bridge | An image with both ISO 9660 and UDF describing the same file data |
| Anchor | The descriptor at sector 256 of a session from which a UDF volume is found |
| Metadata partition | From UDF 2.50, a file of the partition that holds the file set, file entries and directories; a second entry for it is its mirror |
| Partition | The part of a UDF volume that holds files; its blocks are counted from its start |
| File entry | The UDF record of one file or directory: its size, times and extents |
| El Torito | The way a disc says which of its files a computer boots from |
| Boot catalog | The sector listing the boot files, one per platform (BIOS, UEFI) |
| Boot info table | Where a loader ended up, written into the loader itself for it to find the rest |
| Grown volume | A rewritable DVD or Blu-ray added to by writing after its data and then replacing the volume descriptors at its start |
| Check | Reading every file of a disc to find those that cannot be read; nothing is compared with an original |
| CD-TEXT | Titles and performers of an audio CD, kept in the lead-in as 18-byte packs |
| Lead-in | The area before a CD's first track; it holds the table of contents and CD-TEXT |
| Hybrid image | A disc image that also boots from a USB stick, through an MBR partition table in its first sector |
| Overburn | Writing a CD past the capacity it states |
| Layer break | The sector of a dual layer disc where the second layer begins |
| Spare area | Sectors of a Blu-ray set aside to stand in for defective ones |
| Virtual partition | UDF layout for write-once discs: a table (VAT) says where each block now is |
| Sparable partition | UDF layout for rewritable discs: a sparing table moves packets off bad spots |
