# Changelog

Each release takes its notes from here: add a section `## <version>` before tagging.

## 0.0.6

- Verifying after a burn compares the disc byte for byte with the image, read
  again from its files, in place of checksums. A second thread compares, so the
  drive is not kept waiting. A file that changes between the writing and the
  reading back now shows as a failed verify.
- The library's `verify` takes the image again, and may tell of a range that
  differs a little after it was read.

## 0.0.5

- `pyro burn --each` names each file as it is written and read back, and the
  files on bad sectors as soon as they are found. It does so for a finished
  image too, if its files can be read.
- The library tells where each file of an image lies, and `verify` whether a bad
  range was unreadable or differs.

## 0.0.4

- `pyro check --map SOURCE TARGET` compares a disc with what `burn` would make of
  the same sources, and says how many of their files match.
- The library's `Contents::compare_tree` does the same for an `IsoBuilder`,
  telling each file and difference as it goes.
- `pyro check --each --map ...` names each file as it is read (`file: PATH`) and
  each problem as soon as it is found.
- `pyro check`, `ls` and `extract` report their progress each thousandth,
  with the sector they got to: `reading NN%  sector D/T`.

## 0.0.3

- Waits for a tray that has to be pushed in for as long as it takes, instead
  of giving up after 10 minutes.
- `--map SOURCE TARGET` puts a source on the disc under a name, with nothing
  read into either: a `=` in a name needs no escaping.
- `pyro burn` shows how far the writing and the verification have got, down to
  the sector, and names each stretch of bad sectors as soon as it is read.
- When a session is added, `pyro burn` says from which sector it writes.
- The library's `verify` passes each bad range to its progress callback.
- `pyro iso --size` says how many sectors an image would take, without reading
  the files or writing anything.
- `pyro` is also released as a Debian package, `pyro_0.0.3_amd64.deb`, for
  Debian, Ubuntu and Linux Mint: `sudo apt install ./pyro_0.0.3_amd64.deb`.

## 0.0.2

- The library and `pyro info` report the write speeds of the disc in the drive.

## 0.0.1

- The first release: the library and the `pyro` command line tool.
