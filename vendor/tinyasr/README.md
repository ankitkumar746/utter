# TinyASR, a copy

The library that runs the TinyASR speech model, by its authors, under the Apache License 2.0
(`LICENSE`).

- From: https://github.com/dkaraush/tinyasr, commit `caecfc07cc1ebc5cc13337642ae7641c56455a6d`.
- `src/` and `LICENSE` are exactly as in that commit. `Cargo.toml` is utter's: only what utter
  builds. Left out: the models, the web page, the C headers.
- Why a copy: the version on crates.io (0.1.0) cannot read today's model files, and the
  repository is more than 1 GB, which everyone who builds utter would have to download.

To update: replace `src/` and `LICENSE` from a newer commit, read what changed, change the
commit above and in `Cargo.toml`'s version, write the new checksums, and run `just check`:

```sh
cd vendor/tinyasr
LC_ALL=C; shasum -a 256 $(find Cargo.toml LICENSE src -type f | sort) > SHA256SUMS
```

Once crates.io has a version that reads the models, use that and delete this folder.
