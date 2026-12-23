# TODO

What is left to do in libpyro and the `pyro` command, as of 2026-12-23.

## Features

- [ ] Layer break on DVD-R DL (only DVD+R DL so far).
- [ ] Spare areas on a BD-R, which needs formatting before the first write
      (only BD-RE so far).
- [ ] `--append` without `--udf` to a disc with UDF: the new session or grown
      volume has ISO 9660 only, and nothing says so. Warn, or add UDF by itself.

## Quality

- [ ] Mutation testing: run it over the UDF, import and contents code, and the
      newer `image/dvdvideo.rs`, `image/compare.rs` and `grow.rs`.
      Earlier runs left survivors in `burn.rs`, `mmc.rs`, `image/iso9660.rs`
      and `sgio.rs` that are not yet sorted into real gaps and harmless ones.
- [ ] Deep directory trees: no Rock Ridge relocation on writing; trees past the
      8 levels of ISO 9660 are written as they are.

## Untested on hardware

- [ ] CD-R, DVD-R, DVD+R, dual layer discs, every kind of Blu-ray. Overburning,
      the layer break and BD-RE spare areas have only run on the simulator.
- [ ] Adding to a BD-RE.
- [ ] Adding UDF to a CD, above all over a session that had none: the partition
      then starts before the session and covers its volume descriptors. Only
      pyro's reader has read such a disc. To check: `burn --keep-open` without
      `--udf`, then `burn --append --udf`, mount in Linux and `check --against`.
- [ ] Booting a computer from a pyro disc, or a hybrid image from a USB stick
      (checked with `xorriso` and `fdisk` only).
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
