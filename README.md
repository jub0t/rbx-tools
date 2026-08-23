# rbx-tools

Pull 3D assets off the Roblox catalog and get Blender-ready geometry out.

| A catalog item… | …imported into Blender |
|---|---|
| ![Roblox catalog page for the Dreads w/ Hat item](docs/catalog-item.png) | ![The same item opened as a mesh in Blender](docs/blender-import.png) |

```bash
cargo build --release
./target/release/rbxfetch 112385235614797 --out ./assets --cookie-file ~/.rbx_cookie
```

The chain is: catalog id → `.rbxm` model → the mesh and texture ids inside it →
Roblox's proprietary `.mesh` binary → glTF or OBJ plus textures.

## Crates

| Crate | What it does |
|---|---|
| [`rbx-mesh`](crates/rbx-mesh) | Parses `FileMesh` v1.00–v7.00. No I/O, no network. Zero deps for v1–v5. |
| [`rbx-asset`](crates/rbx-asset) | Catalog resolution, auth, downloads, walking `.rbxm` for references, and parsing `KeyframeSequence` animations. |
| [`rbxfetch`](crates/rbxfetch) | The CLI. |

`rbx-mesh` is deliberately independent of the rest: it is the stable, reusable
piece, while the catalog endpoints are the part that rots as Roblox moves them.

## Authentication

Assets uploaded in recent years return **401** to anonymous requests.

That is an authentication gate, **not an ownership gate**. Any logged-in session
can read any public catalog item — the request never consults your inventory. A
**403** is the genuinely restricted case (private or distribution-limited), and
no amount of authentication opens it.

```bash
printf '%s' 'PASTE_ROBLOSECURITY' > ~/.rbx_cookie && chmod 600 ~/.rbx_cookie
./target/release/rbxfetch <id> --cookie-file ~/.rbx_cookie
```

Prefer `--cookie-file` over `--cookie`, which leaks the value into shell history.
A `.ROBLOSECURITY` cookie is full account access — treat it like a password. The
tool validates it up front and tells you who you are logged in as, because an
expired cookie otherwise looks exactly like a missing one, twenty failed requests
later.

## Store / toolbox models

Free Creator Store models (`create.roblox.com/store/asset/...`) get the
**assembled-scene** treatment: the `.rbxm` is parsed as a scene, and every
visible part is exported placed by its CFrame into a single
`<name>_scene.gltf` — alongside the loose meshes.

That covers geometry that never existed as a downloadable asset:

- **Part primitives** — blocks, wedges, corner wedges, cylinders, balls —
  generated from `Size`, with part colour and transparency as materials.
- **Decals and Textures** on block faces, as per-face materials. Tiled
  `Texture` instances keep their `StudsPerTile` repeat via
  `KHR_texture_transform` (Blender imports it as a UV-scale mapping node).
- **MeshParts** stretched to their part size, and classic `SpecialMesh`
  parts at their mesh scale.

Two approximations to know about: **unions** (CSG) are skipped, because
their geometry lives in an obfuscated editor blob rather than the model
file — the raw `.rbxm`s are still saved — and **truss parts** export as
solid blocks.

## Output formats

**glTF is the default and the better choice.** Roblox and glTF agree on
handedness (Y-up, right-handed) and UV origin, so it needs no axis swap and no V
flip, and it carries the full material — normal, roughness and metalness maps all
arrive wired up in Blender.

OBJ is available via `--format obj` for wider tool support, but MTL only really
carries a diffuse map, so the other PBR channels are dropped. Import it with
**Y up, -Z forward**.

```bash
rbxfetch <id> --format both --scale 0.28   # 0.28 converts studs to metres
```

Every catalog fetch also saves the item's **rendered catalog image**
(`…_image_<id>.png`): the transparent-background PNG the catalog page shows,
served by the 2D thumbnail API. For items whose texture is a bare UV atlas
(faces, for one), this render is the only usable "picture of the item".
`--image-size 700x700` picks another of the service's fixed sizes; `--no-image`
skips it.

## Not every catalog id has geometry

The catalog is a grab bag, and the tool says which kind it found rather than
failing confusingly:

- **Geometry** — hats, hair, accessories, heads. What you want.
- **Flat** — shirts, pants, t-shirts, decals. A texture painted on the stock
  avatar; no mesh exists, but the clothing template image is extracted and
  labelled (`…_template_<id>.png`), and the run counts as a success.
- **Layered** — modern layered clothing (shirts, jackets, shoes, skirts). See
  below; `--thumb3d` composites it onto a mannequin.
- **Animation** — emotes, mood animations, walk/idle/run cycles. No geometry,
  but the keyframe data is parsed and exported as a glTF skeleton animation.
- **Bundle** — several assets under one id. Pass `--bundle`.

## Layered clothing

A layered garment is an `Accessory` holding three meshes, not one. The `MeshPart`
carries the garment you want, and a `WrapLayer` beside it carries two low-poly
control hulls — `CageMeshId`, the garment's own cage, and `ReferenceMeshId`, the
body it was fitted to. Roblox deforms the first onto the second at wear time.

The cages are the same file format and roughly the same vertex count as the
garment, so nothing downstream distinguishes them once the referencing property
name is lost. `rbxfetch` tracks that name: cages are saved as raw
`…_cage_<id>.mesh` and skipped by the exporter, leaving one glTF that is the
actual garment with its full PBR material.

```bash
rbxfetch <id> --cages     # also export the cages, for refitting work
rbxfetch <id> --thumb3d   # the garment already draped on a body
```

Standing alone the garment is hollow — it is modelled as a shell around a
reference body that is not included. That is correct, not a broken export; it
only closes up once something wraps it.

## Animations

An animation asset is a `KeyframeSequence`: keyframes stamped with a time, each
holding a tree of joint poses. `rbxfetch <animationId>` detects one by content
(the catalog type id is not trusted), saves the raw `.rbxm`, and writes a
`…_anim.gltf` whose node hierarchy is rebuilt from the pose tree — one
translation and one rotation channel per joint. Blender imports it as animated
empties named after the body parts (`LowerTorso`, `RightUpperArm`, …), ready to
preview or retarget onto a rig such as the one `--avatar` writes.

Two honest caveats. A pose stores the joint's *offset from rest*, and the rest
pose itself belongs to the character, not the animation — so the export places
joints at the stock R15/R6 offsets, which is exact on a standard body and an
approximation elsewhere. And easing styles are dropped: every keyframe
interpolates linearly. Newer curve-based animations (`CurveAnimation`, binary
`FloatCurve` blobs) are recognised and reported but not yet decoded.

## Whole avatars and composited renders

Roblox will render a finished scene server-side — a full avatar, or a single
item worn in place — and hand back OBJ + MTL + textures. Two flags tap that:

```bash
rbxfetch <userId> --avatar --cookie-file ~/.rbx_cookie    # a user's avatar, posed and dressed
rbxfetch <outfitId> --outfit --cookie-file ~/.rbx_cookie  # a saved outfit, nobody wearing it
rbxfetch <assetId> --thumb3d --cookie-file ~/.rbx_cookie  # one item, composited on a body
rbxfetch --build look.json --cookie-file ~/.rbx_cookie    # a look nobody is wearing, from JSON
```

`--avatar` treats the id as a user id and downloads their current character in
one shot. `--outfit` does the same for a saved outfit, so a wardrobe of looks
can be pulled without disturbing the live avatar. `--thumb3d` is the answer to
layered clothing: instead of the raw deformation cage you get the garment draped
on the stock mannequin. The OBJ is patched with the `mtllib` line Roblox omits,
MTL texture references are rewritten to the downloaded files, and `--scale`
applies as usual.

For whole-body composites the first texture is the **body sheet**: every worn
garment already re-cut into Roblox's own UV layout. Rig addons unwrap to that
same layout, so it drops in as the body material with no remapping — which makes
it, not the 585×559 clothing template, the thing to feed a Blender rig.

Note that outfits are ownership-gated at the far end: Roblox will not let an
account put clothing it does not own into an outfit, so a look you want
composited has to be one you own or one somebody is already wearing — or one
described to `--build`, which sidesteps outfits entirely.

The 3D thumbnail service refuses anonymous callers outright, so these flags
always need `--cookie-file` (any account works).

## Building a character from a config

`--build` composites a character that exists nowhere: no user wearing it, no
saved outfit, no ownership. Describe the look in JSON and the same render
pipeline as `--outfit` runs on it — full OBJ + MTL + textures, split part
meshes, and a posable rig glTF:

```bash
rbxfetch --build look.json --cookie-file ~/.rbx_cookie
```

```json
{
  "name": "my look",
  "avatarType": "R15",
  "assets": [
    607785314,
    398633812,
    { "id": 14521029651, "order": 2 }
  ],
  "bodyColors": { "head": "#F3B700", "torso": "#F3B700" },
  "scale": { "height": 1.0, "width": 0.9, "proportion": 0.0, "bodyType": 0.0 }
}
```

Only `assets` is required: catalog ids for clothing, accessories, faces, and
body parts alike. The object form takes layered-clothing metadata (`order`,
innermost first, and `puffiness`). `bodyColors` are hex strings per body part
(`head`, `torso`, `leftArm`, `rightArm`, `leftLeg`, `rightLeg`; unset parts
fall back to grey), and `scale` holds the avatar-editor sliders. Anything not
listed — a missing head, no shirt — falls back to the default blocky body.

This is the endpoint behind the catalog's try-on button
(`POST avatar.roblox.com/v1/avatar/render`, with the avatar definition inlined
in the request), which is why ownership never enters into it. The practical
payoff is the body sheet described above: `…_tex0.png` arrives with the classic
clothing you listed already composited onto the skin colors you chose — a
finished texture for a Blender rig, generated from nothing but a JSON file.

The scratch-outfit route you might expect (`v1–v3/outfits/create`, render,
delete) does *not* work for this, and the tool deliberately avoids it: outfit
creation rejects any asset the account does not own.

## Building

v1–v5 need nothing. v7 (most modern UGC) is Draco-compressed and needs a C++
toolchain, which the default `draco` feature pulls in:

```bash
cargo build --release                          # includes Draco
cargo build --release --no-default-features    # v1-v5 only, pure Rust
```

`draco` is a [cargo feature](https://doc.rust-lang.org/cargo/reference/features.html)
declared in `crates/rbx-mesh/Cargo.toml`, where it switches on the optional
`draco_decoder` dependency. `rbxfetch` re-exports it and enables it by default,
so building the CLI needs no flags. The `package/feature` spelling
(`--features rbx-mesh/draco`) is only needed from the workspace root, where a
bare feature name is ambiguous across member crates.

Test directories are gitignored, so a fresh clone reports zero tests. With the
suite present:

```bash
cargo test --workspace --features rbx-mesh/draco
```

## A note on `reference-python/`

That directory holds the original Python implementation and is not part of the
build — ignore it during normal work. It is kept deliberately as the **test
oracle**: the Rust fixtures assert values produced by running it over the same
files. A rewritten binary parser that is subtly wrong still produces a mesh that
loads fine and merely looks off, and differential testing is what catches that.

```bash
cd reference-python && python3 test_rbxfetch.py   # needs `pip install lz4 DracoPy`
```

## Legal

Roblox's Terms of Service restrict taking assets off-platform, and UGC items
belong to the creators who made them. Your own assets are a non-issue and Roblox
is generally happy about promotional content, but if you render someone else's
UGC, credit the creator.
