# TODO

What is left to do in libpyro and the `pyro` command, as of 2026-12-23.

## Quality

- [ ] Mutation testing: survivors left in `burn.rs` and `mmc.rs` change nothing
      a drive or disc would show; those in `sgio.rs` need a real drive to test,
      since on `/dev/null` the call always fails. In `image/iso9660.rs` 27 are
      left: padding bytes, defaults for items that are not files and the
      arithmetic of `IsoImage::read` are the kinds not tested.
- [ ] Mutants still alive in the UDF reader: implementation use in a directory
      entry and extended attributes in a file entry, which pyro never writes,
      so no test image has them.
- [ ] Without Rock Ridge, trees past the 8 levels or 255 character paths of
      ISO 9660 are written as they are.

## Untested on hardware

- [ ] DVD+R, dual layer discs, every kind of Blu-ray; disc-at-once on DVD-R
      (the drives tried take incremental writing, also for a disc pyro then
      closes). On CD-R only two sessions of data have been
      written, not disc-at-once, audio or closing the disc. Overburning,
      the layer break (for DVD-R DL written from MMC-6 alone) and the spare
      areas of BD-RE and BD-R have only run on the simulator. BD-R format types 00h and 32h and subtype 1 are inferred from
      what libburn does.
- [ ] Adding to a BD-RE.
- [x] Booting a computer from a pyro disc: a bootable DVD works (owner,
      2026-12-23; BIOS or UEFI not recorded).
- [ ] Booting a hybrid image from a USB stick (checked with `xorriso` and
      `fdisk` only).
- [ ] Audio CD and its CD-TEXT in a stand-alone player.
- [ ] A `--dvd-video` disc in a stand-alone DVD player.
- [ ] A `--bd-video` disc in a Blu-ray player; whether a player also wants
      `.m2ts` files aligned to 32 sectors, which pyro does not do (unknown).
- [ ] UDF 2.50 in Windows, macOS and a Blu-ray player, and UDF 2.60 anywhere
      but 7-Zip. Linux has mounted a 2.50 DVD+RW pyro wrote.

## Open questions

- [ ] The first full blank on one drive failed with sense 3/51/00; the retry
      worked. Cause unknown.
      It did not recur: a full blank right after a reload and another 90 s later
      both worked.
