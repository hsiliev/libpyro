# AGENTS.md

libpyro is to be a Linux disc burning library, with the command line tool
`pyro`, with no dependencies: no external burning programs and no burning or
filesystem libraries (owner, 2026-12-22). It is written in Rust. The owner asked
for the
implementation of the library, libpyro, to start (same day). Other Linux
libraries are permitted, but propose each one and get permission before using it
(same day).

## Rules

- Never commit Nero software or decompiled code.
- Do not patch or bypass Nero's licensing.
- Do not write to, blank or format a physical disc without asking the user first.
- Label claims observed / inferred / unknown.

## libburnia reference

pyro does not depend on libburnia (see above). It follows best practice and
borrows ideas from open-source projects, not code
(owner,
2026-12-22). Do not copy or translate their code: they are GPL and pyro is
licensed under Apache 2.0 (`LICENSE`). From Nero pyro uses the ideas (behaviour) and the
drive and disc databases (owner, 2026-12-22), never its code.
Data copied out of Nero's programs is not licensed by Apache 2.0. The owner plans
to keep the drive and disc database out of this repository, under another license
(same day); the README does not discuss it. Drive and disc definitions must be
easy to extend (owner, same day).

libburn, libisofs and libisoburn are cloned to `~/workspace/libburnia-src`
(from `https://dev.lovelyhq.com/libburnia/`; GPL 2).
They are not part of this repository.
