# Vendored unsafe-libyaml 0.2.11

A verbatim copy of [unsafe-libyaml](https://github.com/dtolnay/unsafe-libyaml) 0.2.11 (MIT, see
`LICENSE-MIT`), libyaml 0.2.5 (commit `2c891fc`) transpiled to Rust, with the changes below. They
undo unsafe-libyaml's own departures from libyaml 0.2.5, so that the api reads YAML exactly as
PyYAML's `CSafeLoader` over libyaml 0.2.5 does.

`src/scanner.rs`:

1. `mark.index` counts characters, as libyaml 0.2.5 does (`parser->mark.index ++`): `SKIP`,
   `SKIP_LINE` and `READ` add 1 for any character, and `READ_LINE` adds 1 for NEL, LS and PS
   (CRLF still adds 2). unsafe-libyaml counts bytes. This changes every mark's index, and the
   1024-character limit on simple keys (`yaml_parser_stale_simple_keys`) for keys that are not
   ASCII.
2. The escape error reads "did not find expected hexdecimal number", libyaml 0.2.5's text;
   unsafe-libyaml corrected the spelling.

Nothing else differs from the published crate.

`Cargo.toml` is the published manifest without its dev-dependencies and docs.rs metadata, with
`publish = false`, and allows `unused_assignments`: c2rust's code assigns values it then
overwrites, which compilers newer than the crate warn about, and a path crate's lints are not
capped as a registry crate's are.
