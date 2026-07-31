# rbx-mesh

Parse Roblox `FileMesh` binaries into plain geometry. Covers **every shipped
version, 1.00 through 7.00** — including the Draco-compressed v7 container that
modern UGC ships, which existing Rust parsers stop short of.

```rust
let bytes = std::fs::read("hat.mesh")?;
let mesh = rbx_mesh::parse(&bytes)?;
println!("{} verts, {} tris", mesh.vertices.len(), mesh.lod0().len());
```

## Versions

| Version | Container | Notes |
|---|---|---|
| 1.00 / 1.01 | ASCII | 1.00 stores coordinates at 2x; the parser applies the 0.5 correction |
| 2.00 | Fixed 12-byte header | 3-float UV, optional RGBA |
| 3.00 / 3.01 | Fixed 16-byte header | Adds the LOD offset table |
| 4.00 / 4.01 | Fixed 24-byte header | 2-float UV plus packed tangent, skinning |
| 5.00 | v4 layout | Appends facial-animation data |
| 6.00 | Chunked | `COREMESH` / `LODS` / `SKINNING` / `FACS` / `HSRAVIS` |
| 7.00 | Chunked | `COREMESH` v2 carries a Draco bitstream |

## Levels of detail

From v3 onward one file concatenates every LOD into a single face buffer.
`Mesh::faces` is that whole buffer — rendering it draws the low-detail copies
stacked inside the model. **Use `Mesh::lod0()`**, which is almost always what
you want.

## The `draco` feature

v1–v5 parse with **zero dependencies**. v7 geometry is a Draco bitstream, and
there is no production-ready pure-Rust decoder yet, so support is opt-in and
pulls in a C++ toolchain:

```toml
rbx-mesh = { version = "0.1", features = ["draco"] }
```

Without it, a v7 file is still recognised and fails with `Error::DracoUnavailable`
rather than a generic parse error.

## Robustness

These bytes come off the network, so every header field is treated as hostile.
All reads are bounds-checked, the crate is `#![forbid(unsafe_code)]`, and the
Draco binding's panic-on-malformed-input is contained rather than allowed to
abort the process.

Two structures are recovered by consistency-checking rather than hardcoded
offsets, because their layout has shifted between Roblox builds: the LOD table
(accepted only if it forms a coherent partition of the face buffer) and the
Draco index width (accepted only if every index addresses a real vertex).

## Tests

> Test directories are gitignored, so a fresh clone has no `tests/` and
> `cargo test` reports zero tests. The suite lives outside version control by
> design — its fixtures are multi-hundred-kilobyte binary meshes.

Expected values are differential — produced by running a separate Python
implementation over the same fixtures, so a silent off-by-one in either shows up
as a mismatch instead of a mesh that merely looks a bit wrong.

```
cargo test -p rbx-mesh                    # v1-v5
cargo test -p rbx-mesh --features draco   # adds v7
```
