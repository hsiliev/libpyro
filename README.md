# libpyro

A disc burning library for Linux (CD, DVD, Blu-ray), written in Rust, with the
command line tool `pyro`. It talks to the drive with its own MMC commands and
builds disc images itself: no external burning programs and no burning or
filesystem libraries.

Please report problems in the
[issue tracker](https://github.com/hsiliev/libpyro/issues).

## What is there

`libpyro` can:

- list optical drives and report the disc in them
- burn a data image to CD-R/RW, DVD, or Blu-ray, with a test write where the
  disc allows one
- burn WAV files to an audio CD, with or without pauses between tracks
- blank and format rewritable discs
- verify a disc against what was sent to it
- build ISO 9660 images with Joliet and Rock Ridge, optionally with UDF 1.02,
  2.50 or 2.60
  over the same files, and burn them without an image file
- add files and keep the earlier ones: a new session on CD, DVD-R, DVD+R and
  BD-R, or a grown volume on rewritable DVD and Blu-ray. UDF can be added this
  way too; on a rewritable disc only if it had UDF from the start
- make images and discs bootable by BIOS and UEFI (El Torito), from a disc
  or, as hybrid images, a USB stick
- list, extract and check the files of a disc or image, or compare them with a
  directory
- read UDF volumes, including packet-written discs with virtual or sparable
  partitions, and the metadata partition of UDF 2.50 and 2.60
- write a DVD-Video (`--dvd-video`), its files where a player looks for them,
  and a Blu-ray video (`--bd-video`), a BDMV folder with UDF 2.50
- overburn a CD, set the layer break of a DVD+R DL or DVD-R DL, choose the spare areas of
  a BD-RE and format a blank BD-R to have them (none of these tried on a real
  disc)
- read per-drive settings from `<vendor>/<product>.toml` files (see below)

pyro makes video discs from finished `VIDEO_TS` and `BDMV`
folders; it does not convert video.

## Audio files

Audio CDs are made from **WAV files only**: 44.1 kHz, 16-bit stereo. pyro does
not read MP3, FLAC, Ogg or other compressed audio, and does not resample. This
is on purpose: it would need a decoder library, and pyro has no dependencies.

Convert such files first, for example with `sox`:

```sh
for f in *.flac; do sox "$f" -r 44100 -b 16 -c 2 "${f%.flac}.wav"; done
pyro audio --title "Album" *.wav
```

To keep them compressed, burn them as ordinary files (`pyro burn music/`); many
players read such an "MP3 CD".

## Command line

```sh
pyro drives                              # list the drives
pyro -d /dev/sr0 info                    # the disc in it and its write speeds
pyro -d /dev/sr0 ls                      # its files
pyro extract out --image backup.iso      # copy them out; also from a disc
pyro -d /dev/sr0 check                   # read every file
pyro burn photos notes.txt=/docs/n.txt   # build an image and write it
pyro iso -o a.iso --map a=b x=y           # two names, taken as they are
pyro burn --image backup.iso             # write a finished image
pyro burn --keep-open photos             # leave the disc open
pyro burn --keep-open --append more      # add files, keep the earlier ones
pyro burn --each photos                   # name each file as it is written and read back
pyro iso -o boot.iso --boot isolinux/isolinux.bin --boot-info-table \
    --efi-boot efi.img tree=/          # a bootable image
pyro iso -o usb.iso --boot boot/grub/core.img --boot-info-table \
    --grub-mbr boot_hybrid.img tree=/  # also boots from a USB stick
pyro audio 01.wav 02.wav 03.wav          # write an audio CD
pyro audio --title "Album" *.wav         # the same with CD-TEXT
pyro burn --layer-break 2000000 dir/     # where a DVD±R DL changes layer
pyro format --spare none                 # a BD-RE without spare areas
pyro format --spare least                # spare areas on a blank BD-R, for good
pyro iso -o backup.iso photos            # build an image only
pyro iso --size --udf photos             # how many sectors it would take
pyro burn --udf-version 2.50 films/       # with UDF 2.50
pyro check                               # read every file of the disc
pyro check --against photos              # compare the disc with a directory
pyro check --map ~/photos /pictures      # ... or with what burn makes of it
pyro blank                               # erase a CD-RW or DVD-RW
pyro close                               # after an interrupted burn
pyro eject                               # unlock and open the tray
```

`pyro help` lists all options. With more than one drive, `-d` is required.
pyro asks before it destroys data (`-y` to skip the question), verifies each
burn, and on Ctrl-C ends the burn and unlocks the tray.
If the tray cannot close itself, pyro asks you to push it in and waits until you
do, looking every 5 seconds, and every 10 after 10 minutes; no key press is
needed.

## Drive settings

A file for each drive, under the vendor and product names that `pyro drives`
shows, with a default for the whole vendor:

```text
~/.config/pyro/drives/
  HL-DT-ST/
    default.toml          # every drive of this vendor
    BD-RE BU40N.toml      # this one, over the default
```

Every setting there is, as an example. All are optional: keep only the lines the
drive needs. A misspelled name is an error that names the file.

```toml
firmware = "1.07"           # use this file only for this firmware, the last
                            # word `pyro drives` shows
tray_can_close = false      # slim drives: ask to push the tray in (default: true)
max_write_speed_kb = 5540   # in kB/s; --speed overrides it (default: the drive's choice)
send_opc = true             # calibrate the laser before writing a CD (default: false)
buffer_mib = 160            # pyro's own write buffer (default: 80)
transfer_sectors = 32       # per write command, at most 32, a multiple of 16 on
                            # DVD and 32 on Blu-ray (default: 16; Blu-ray: 32)
```

A `/` in a name is written as `_`. The directories are read in this order, each
over the one before: `/usr/share/pyro/drives`, `/etc/pyro/drives`,
`~/.config/pyro/drives`, then any `--config DIR`.

## Install

On Debian, Ubuntu or Linux Mint, take `pyro_<version>_amd64.deb` from a release
(0.0.3 or later):

```sh
sudo apt install ./pyro_<version>_amd64.deb
```

## Build

A current stable Rust toolchain, from the repository root:

```sh
cargo test
cargo build --release   # the tool is target/release/pyro
packaging/build-deb.sh 0.0.0   # a .deb of it, in target/deb
```

Burning, blanking and formatting destroy data on the disc.

## Repository

| Path | Content |
|---|---|
| [pyro/](pyro/) | The command line tool |
| [libpyro/](libpyro/) | The library; terms in [GLOSSARY.md](libpyro/GLOSSARY.md) |

## License

Apache License 2.0; see [LICENSE](LICENSE).
