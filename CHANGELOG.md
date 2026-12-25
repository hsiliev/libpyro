# Changelog

Each release takes its notes from here: add a section `## <version>` before tagging.

## 0.0.3

- `pyro burn` shows how far the writing and the verification have got, down to
  the sector, and names each stretch of bad sectors as soon as it is read.
- When a session is added, `pyro burn` says from which sector it writes.
- The library's `verify` passes each bad range to its progress callback.
- `pyro iso --size` says how many sectors an image would take, without reading
  the files or writing anything.
- `pyro` is also released as a Debian package, `pyro_0.0.3_amd64.deb`, for
  Debian, Ubuntu and Linux Mint: `sudo apt install ./pyro_0.0.3_amd64.deb`.

**Not ready for use.** Data burns have worked on CD-R, CD-RW, DVD+RW and DVD-R,
and audio CDs on CD-RW, in three drives. DVD+R, dual layer and Blu-ray are tested
only against a simulated drive.

## 0.0.2

- The library and `pyro info` report the write speeds of the disc in the drive.

## 0.0.1

- The first release: the library and the `pyro` command line tool.
