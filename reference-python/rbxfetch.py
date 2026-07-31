#!/usr/bin/env python3
"""
rbxfetch - pull raw 3D assets off Roblox by catalog/asset id and dump
Blender-ready OBJ + textures.

Pipeline:
    catalog id
      -> asset id(s)                       (economy / bundle details)
      -> .rbxm model                       (assetdelivery)
      -> MeshId / TextureId / PBR map ids  (rbxm chunk scan)
      -> .mesh binary                      (assetdelivery)
      -> .obj + .mtl + .png                (on disk, ready to import)

stdlib only. Python 3.8+.

Usage:
    python rbxfetch.py 1234567890
    python rbxfetch.py 1234567890 --out ./assets --cookie "$ROBLOSECURITY"
    python rbxfetch.py 987654 --bundle
"""

import argparse
import json
import os
import re
import struct
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

UA = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) rbxfetch/1.0"

ASSET_URL = "https://assetdelivery.roblox.com/v1/asset/?id={}"
ASSET_META_URL = "https://assetdelivery.roblox.com/v1/assetId/{}"
ECONOMY_URL = "https://economy.roblox.com/v2/assets/{}/details"
BUNDLE_URL = "https://catalog.roblox.com/v1/bundles/{}/details"
WHOAMI_URL = "https://users.roblox.com/v1/users/authenticated"

# rbxm property names we care about -> role label used for output filenames
TEXTURE_ROLES = {
    "textureid": "texture",
    "texture": "texture",
    "colormap": "basecolor",
    "normalmap": "normal",
    "roughnessmap": "roughness",
    "metalnessmap": "metalness",
}
MESH_ROLES = {"meshid", "mesh", "meshpart", "basemeshid"}

# Roblox assetType ids. Catalog items are a grab-bag: some carry geometry,
# some are flat images painted onto the stock avatar, some are neither.
ASSET_TYPES = {
    1: ("Image", "2d"), 2: ("T-Shirt", "2d"), 3: ("Audio", "other"),
    4: ("Mesh", "3d"), 8: ("Hat", "3d"), 11: ("Shirt", "2d"),
    12: ("Pants", "2d"), 13: ("Decal", "2d"), 17: ("Head", "3d"),
    18: ("Face", "2d"), 19: ("Gear", "3d"), 24: ("Animation", "other"),
    27: ("Torso", "3d"), 28: ("RightArm", "3d"), 29: ("LeftArm", "3d"),
    30: ("LeftLeg", "3d"), 31: ("RightLeg", "3d"), 32: ("Package", "bundle"),
    40: ("MeshPart", "3d"), 41: ("HairAccessory", "3d"),
    42: ("FaceAccessory", "3d"), 43: ("NeckAccessory", "3d"),
    44: ("ShoulderAccessory", "3d"), 45: ("FrontAccessory", "3d"),
    46: ("BackAccessory", "3d"), 47: ("WaistAccessory", "3d"),
    57: ("TShirtAccessory", "layered"), 58: ("ShirtAccessory", "layered"),
    59: ("PantsAccessory", "layered"), 60: ("JacketAccessory", "layered"),
    61: ("SweaterAccessory", "layered"), 62: ("ShortsAccessory", "layered"),
    63: ("LeftShoeAccessory", "layered"), 64: ("RightShoeAccessory", "layered"),
    65: ("DressSkirtAccessory", "layered"), 66: ("FontFamily", "other"),
    67: ("EyebrowAccessory", "3d"), 68: ("EyebrowAccessory", "3d"),
    69: ("EyelashAccessory", "3d"), 70: ("MoodAnimation", "other"),
    71: ("DynamicHead", "3d"), 73: ("EmoteAnimation", "other"),
    78: ("Video", "other"),
}


def describe_type(type_id):
    return ASSET_TYPES.get(type_id, ("AssetType{}".format(type_id), "unknown"))


# --------------------------------------------------------------------------
# HTTP
# --------------------------------------------------------------------------

def http_get(url, cookie=None, retries=4, timeout=30):
    """GET a URL, returning raw bytes. Retries on 429/5xx."""
    headers = {"User-Agent": UA, "Accept": "*/*"}
    if cookie:
        headers["Cookie"] = ".ROBLOSECURITY=" + cookie

    last = None
    for attempt in range(retries):
        req = urllib.request.Request(url, headers=headers)
        try:
            with urllib.request.urlopen(req, timeout=timeout) as r:
                return r.read()
        except urllib.error.HTTPError as e:
            last = e
            if e.code in (429, 500, 502, 503, 504):
                wait = 1.5 * (2 ** attempt)
                sys.stderr.write(
                    "  http {} on {} - retrying in {:.1f}s\n".format(e.code, url, wait)
                )
                time.sleep(wait)
                continue
            raise
        except urllib.error.URLError as e:
            last = e
            time.sleep(1.5 * (2 ** attempt))
    raise RuntimeError("GET failed after {} tries: {} ({})".format(retries, url, last))


def http_json(url, cookie=None):
    return json.loads(http_get(url, cookie).decode("utf-8", "replace"))


class NeedsAuth(Exception):
    """401 from Roblox: no valid session. Any logged-in account fixes this."""


class Forbidden(Exception):
    """403 from Roblox: session is valid but this asset is genuinely restricted."""


def fetch_asset(asset_id, cookie=None):
    """Download an asset's raw bytes. Falls back to the CDN-location endpoint."""
    try:
        return http_get(ASSET_URL.format(asset_id), cookie)
    except urllib.error.HTTPError as e:
        if e.code == 401:
            raise NeedsAuth(
                "asset {} needs a logged-in session (pass --cookie / --cookie-file)"
                .format(asset_id))
        if e.code == 403:
            raise Forbidden(
                "asset {} is restricted - private, or the creator limited "
                "distribution".format(asset_id))
        if e.code != 404:
            raise
    meta = http_json(ASSET_META_URL.format(asset_id), cookie)
    loc = meta.get("location")
    if not loc:
        raise RuntimeError("no CDN location for asset {}".format(asset_id))
    return http_get(loc, cookie)


def whoami(cookie):
    """Validate a cookie up front. Expired cookies are the #1 failure mode."""
    try:
        d = http_json(WHOAMI_URL, cookie)
        return d.get("name"), d.get("id")
    except urllib.error.HTTPError as e:
        if e.code == 401:
            return None, None
        raise


def load_cookie(value, path):
    """Cookie from --cookie-file (preferred), --cookie, or $ROBLOSECURITY."""
    if path:
        return Path(path).expanduser().read_text().strip()
    return (value or "").strip() or None


# --------------------------------------------------------------------------
# Catalog / bundle resolution
# --------------------------------------------------------------------------

def resolve_item(item_id, cookie=None, force_bundle=False):
    """Return a list of (asset_id, label) to walk."""
    if not force_bundle:
        try:
            d = http_json(ECONOMY_URL.format(item_id), cookie)
            name = d.get("Name") or "asset"
            tname, kind = describe_type(d.get("AssetTypeId"))
            print("  item: {} [{}]".format(name, tname))
            if kind == "2d":
                print("  note: {} is a flat texture painted on the stock avatar - "
                      "expect images, no geometry.".format(tname))
            elif kind == "layered":
                print("  note: {} is layered clothing - the mesh is a deformable "
                      "cage meant to wrap a body.".format(tname))
            elif kind == "other":
                print("  note: {} carries no 3D geometry.".format(tname))
            return [(int(d.get("AssetId", item_id)), slug(name))]
        except urllib.error.HTTPError as e:
            if e.code != 404:
                raise
            print("  not an asset id, trying bundle...")

    d = http_json(BUNDLE_URL.format(item_id), cookie)
    print("  bundle: {}".format(d.get("name")))
    out = []
    for it in d.get("items", []):
        if it.get("type") == "Asset":
            out.append((int(it["id"]), slug(it.get("name", "part"))))
    if not out:
        raise RuntimeError("bundle {} has no asset items".format(item_id))
    return out


def slug(s):
    s = re.sub(r"[^A-Za-z0-9._-]+", "_", s or "asset").strip("_")
    return s[:60] or "asset"


# --------------------------------------------------------------------------
# LZ4 block decompression (rbxm chunks) - no third-party deps
# --------------------------------------------------------------------------

def lz4_decompress(src, dest_size):
    dst = bytearray()
    i, n = 0, len(src)
    while i < n:
        token = src[i]
        i += 1
        lit = token >> 4
        if lit == 15:
            while True:
                b = src[i]
                i += 1
                lit += b
                if b != 255:
                    break
        dst += src[i:i + lit]
        i += lit
        if len(dst) >= dest_size or i + 1 >= n:
            break
        offset = src[i] | (src[i + 1] << 8)
        i += 2
        mlen = token & 0x0F
        if mlen == 15:
            while True:
                b = src[i]
                i += 1
                mlen += b
                if b != 255:
                    break
        mlen += 4
        start = len(dst) - offset
        if start < 0:
            break
        for k in range(mlen):
            dst.append(dst[start + k])
    return bytes(dst)


def zstd_decompress(src):
    try:
        from compression import zstd  # py3.14+
        return zstd.decompress(src)
    except Exception:
        pass
    try:
        import zstandard
        return zstandard.ZstdDecompressor().decompress(src)
    except Exception:
        return None


# --------------------------------------------------------------------------
# rbxm / rbxmx scanning
# --------------------------------------------------------------------------

RBXM_MAGIC = b"<roblox!"
RBXMX_MAGIC = b"<roblox"
ID_RE = re.compile(rb"(?:rbxassetid://|roblox\.com/asset/?\?id=|assetdelivery[^\s\"<]*id=)(\d{4,})")


def iter_rbxm_chunks(data):
    """Yield (chunk_name, decompressed_payload) for a binary .rbxm."""
    off = 32  # 14-byte signature + version/counts/reserved
    n = len(data)
    while off + 16 <= n:
        name = data[off:off + 4]
        comp_len, uncomp_len = struct.unpack_from("<II", data, off + 4)
        off += 16
        if name == b"END\x00":
            break
        if comp_len == 0:
            payload = data[off:off + uncomp_len]
            off += uncomp_len
        else:
            blob = data[off:off + comp_len]
            off += comp_len
            if blob[:4] == b"\x28\xb5\x2f\xfd":
                payload = zstd_decompress(blob)
                if payload is None:
                    sys.stderr.write(
                        "  ! zstd chunk skipped (pip install zstandard for full support)\n"
                    )
                    continue
            else:
                try:
                    payload = lz4_decompress(blob, uncomp_len)
                except Exception:
                    continue
        yield name, payload


def prop_name(payload):
    """PROP chunk payload = int32 classIndex, uint32 nameLen, name, uint8 type, ..."""
    if len(payload) < 9:
        return None
    (name_len,) = struct.unpack_from("<I", payload, 4)
    if not (0 < name_len < 256) or len(payload) < 8 + name_len:
        return None
    try:
        return payload[8:8 + name_len].decode("utf-8")
    except UnicodeDecodeError:
        return None


def scan_model(data):
    """Return {asset_id: role} for every asset reference in a model file."""
    refs = {}

    def note(aid, role):
        aid = int(aid)
        if aid not in refs or refs[aid] == "unknown":
            refs[aid] = role

    if data.startswith(RBXM_MAGIC):
        for name, payload in iter_rbxm_chunks(data):
            if name != b"PROP":
                continue
            pname = (prop_name(payload) or "").lower()
            role = "unknown"
            if pname in MESH_ROLES:
                role = "mesh"
            elif pname in TEXTURE_ROLES:
                role = TEXTURE_ROLES[pname]
            for m in ID_RE.finditer(payload):
                note(m.group(1), role)
    else:
        # XML .rbxmx - property names sit in name="..." attributes
        for m in re.finditer(
            rb'name="([A-Za-z]+)"[^>]*>\s*([^<]*)</', data, re.I
        ):
            pname = m.group(1).decode("ascii", "replace").lower()
            role = "mesh" if pname in MESH_ROLES else TEXTURE_ROLES.get(pname, "unknown")
            for im in ID_RE.finditer(m.group(2)):
                note(im.group(1), role)
        for m in ID_RE.finditer(data):
            note(m.group(1), "unknown")
    return refs


# --------------------------------------------------------------------------
# Roblox .mesh parsing
# --------------------------------------------------------------------------

class Mesh:
    def __init__(self, version):
        self.version = version
        self.pos = []
        self.nrm = []
        self.uv = []
        self.faces = []

    def __repr__(self):
        return "<Mesh v{} verts={} faces={}>".format(
            self.version, len(self.pos), len(self.faces)
        )


def parse_mesh(data):
    if not data.startswith(b"version "):
        raise ValueError("not a Roblox mesh (bad magic)")
    nl = data.index(b"\n")
    version = data[8:nl].decode("ascii").strip()
    major = int(version.split(".")[0])
    body = data[nl + 1:]

    # v6+ dropped fixed headers for modular chunks (COREMESH/LODS/SKINNING/...)
    if body[:8] == b"COREMESH":
        return _parse_chunked(body, version)
    if major == 1:
        return _parse_v1(body, version)
    if major == 2:
        return _parse_v2(body, version)
    if major in (3, 4, 5):
        return _parse_v3plus(body, version, major)
    raise ValueError("unsupported mesh version " + version)


def draco_decode(blob):
    """Decode a Draco blob. Needs DracoPy - pure-python Draco is not practical."""
    try:
        import DracoPy
    except ImportError:
        raise ValueError(
            "mesh v7 is Draco-compressed - run: pip install DracoPy numpy")
    return DracoPy.decode(blob)


def iter_mesh_chunks(body):
    """v6/v7 container: 8-byte padded name, uint32 version, uint32 size, payload."""
    off, n = 0, len(body)
    while off + 16 <= n:
        name = body[off:off + 8].rstrip(b"\x00")
        cver, csize = struct.unpack_from("<II", body, off + 8)
        start = off + 16
        if csize < 0 or start + csize > n:
            break
        yield name, cver, body[start:start + csize]
        off = start + csize


def _lod_offsets(payload, nfaces):
    """LODS payload holds a count then monotonic face offsets.

    Field layout ahead of the count has shifted between builds, so instead of
    hardcoding it we accept the one reading that is self-consistent: k offsets,
    non-decreasing, starting at 0 and ending exactly at nfaces.
    """
    for off in range(0, max(0, len(payload) - 4)):
        (k,) = struct.unpack_from("<I", payload, off)
        if not (2 <= k <= 64) or off + 4 + k * 4 > len(payload):
            continue
        vals = struct.unpack_from("<" + "I" * k, payload, off + 4)
        if vals[0] == 0 and vals[-1] == nfaces and \
                all(vals[i] <= vals[i + 1] for i in range(k - 1)):
            return vals
    return None


def _parse_chunked(body, version):
    """v6/v7: modular chunks. COREMESH v2 carries a Draco bitstream."""
    m = Mesh(version)
    lod_payload = None

    for name, cver, payload in iter_mesh_chunks(body):
        if name == b"COREMESH":
            if cver < 2:
                raise ValueError(
                    "COREMESH chunk v{} (uncompressed) is not supported yet - "
                    "only the Draco variant (v2) is".format(cver))
            (draco_len,) = struct.unpack_from("<I", payload, 0)
            blob = payload[4:4 + draco_len]
            if blob[:5] != b"DRACO":
                raise ValueError("COREMESH v2 payload is not a Draco bitstream")
            dm = draco_decode(blob)

            m.pos = [tuple(float(c) for c in p) for p in dm.points]
            m.faces = [tuple(int(i) for i in f) for f in dm.faces]

            uv = getattr(dm, "tex_coord", None)
            m.uv = ([(float(t[0]), float(t[1])) for t in uv]
                    if uv is not None and len(uv) else [(0.0, 0.0)] * len(m.pos))

            nrm = getattr(dm, "normals", None)
            m.nrm = ([tuple(float(c) for c in nv) for nv in nrm]
                     if nrm is not None and len(nrm)
                     else compute_normals(m.pos, m.faces))
        elif name == b"LODS":
            lod_payload = payload

    if not m.pos:
        raise ValueError("no COREMESH chunk found in v6/v7 container")

    if lod_payload:
        lods = _lod_offsets(lod_payload, len(m.faces))
        if lods and lods[1] > 0:
            m.faces = m.faces[lods[0]:lods[1]]
    return m


def compute_normals(pos, faces):
    """Area-weighted smooth normals - Draco usually drops the normal attribute."""
    acc = [[0.0, 0.0, 0.0] for _ in pos]
    for a, b, c in faces:
        if a >= len(pos) or b >= len(pos) or c >= len(pos):
            continue
        ax, ay, az = pos[a]
        bx, by, bz = pos[b]
        cx, cy, cz = pos[c]
        ux, uy, uz = bx - ax, by - ay, bz - az
        vx, vy, vz = cx - ax, cy - ay, cz - az
        nx, ny, nz = uy * vz - uz * vy, uz * vx - ux * vz, ux * vy - uy * vx
        for i in (a, b, c):
            acc[i][0] += nx
            acc[i][1] += ny
            acc[i][2] += nz
    out = []
    for nx, ny, nz in acc:
        ln = (nx * nx + ny * ny + nz * nz) ** 0.5
        out.append((nx / ln, ny / ln, nz / ln) if ln > 1e-12 else (0.0, 1.0, 0.0))
    return out


def _parse_v1(body, version):
    """ASCII: face count on line 1, then [x,y,z][nx,ny,nz][u,v,w] triples."""
    m = Mesh(version)
    text = body.decode("ascii", "replace")
    lines = text.split("\n", 1)
    scale = 0.5 if version.startswith("1.00") else 1.0
    payload = lines[1] if len(lines) > 1 else ""
    vecs = re.findall(r"\[([^\]]*)\]", payload)
    tris = []
    for i in range(0, len(vecs) - 2, 3):
        p = [float(x) for x in vecs[i].split(",")]
        nvec = [float(x) for x in vecs[i + 1].split(",")]
        t = [float(x) for x in vecs[i + 2].split(",")]
        m.pos.append((p[0] * scale, p[1] * scale, p[2] * scale))
        m.nrm.append(tuple(nvec[:3]))
        m.uv.append((t[0], t[1]))
        tris.append(len(m.pos) - 1)
    for i in range(0, len(tris) - 2, 3):
        m.faces.append((tris[i], tris[i + 1], tris[i + 2]))
    return m


def _parse_v2(body, version):
    (hdr_size,) = struct.unpack_from("<H", body, 0)
    vsize, fsize = struct.unpack_from("<BB", body, 2)
    nverts, nfaces = struct.unpack_from("<II", body, 4)
    off = hdr_size
    m = Mesh(version)
    _read_verts(m, body, off, nverts, vsize, uv3=(vsize >= 36))
    off += nverts * vsize
    _read_faces(m, body, off, nfaces, fsize)
    return m


def _parse_v3plus(body, version, major):
    (hdr_size,) = struct.unpack_from("<H", body, 0)
    if major == 3:
        vsize, fsize = struct.unpack_from("<BB", body, 2)
        nlods = struct.unpack_from("<H", body, 6)[0]
        nverts, nfaces = struct.unpack_from("<II", body, 8)
        uv3 = vsize >= 36
    else:
        # v4/v5/v6: fixed 40-byte vertex (pos, normal, uv2, tangent4B, rgba4B)
        vsize, fsize = 40, 12
        nverts, nfaces = struct.unpack_from("<II", body, 4)
        nlods = struct.unpack_from("<H", body, 12)[0]
        uv3 = False

    off = hdr_size
    m = Mesh(version)
    _read_verts(m, body, off, nverts, vsize, uv3=uv3)
    off += nverts * vsize
    _read_faces(m, body, off, nfaces, fsize)
    off += nfaces * fsize

    # LOD offsets: keep only LOD 0 so we don't stack lower-detail copies
    if nlods >= 2 and off + nlods * 4 <= len(body):
        lods = struct.unpack_from("<" + "I" * nlods, body, off)
        if all(lods[i] <= lods[i + 1] for i in range(nlods - 1)) and lods[-1] <= nfaces:
            a, b = lods[0], lods[1]
            if b > a:
                m.faces = m.faces[a:b]
    return m


def _read_verts(m, body, off, nverts, vsize, uv3):
    need = off + nverts * vsize
    if need > len(body):
        raise ValueError("vertex buffer overruns file ({} > {})".format(need, len(body)))
    for i in range(nverts):
        base = off + i * vsize
        px, py, pz, nx, ny, nz = struct.unpack_from("<6f", body, base)
        u, v = struct.unpack_from("<2f", body, base + 24)
        m.pos.append((px, py, pz))
        m.nrm.append((nx, ny, nz))
        m.uv.append((u, v))


def _read_faces(m, body, off, nfaces, fsize):
    need = off + nfaces * fsize
    if need > len(body):
        raise ValueError("face buffer overruns file ({} > {})".format(need, len(body)))
    for i in range(nfaces):
        a, b, c = struct.unpack_from("<3I", body, off + i * fsize)
        m.faces.append((a, b, c))


# --------------------------------------------------------------------------
# OBJ / MTL output
# --------------------------------------------------------------------------

def write_obj(mesh, obj_path, texture_name=None, flip_uv=True, scale=1.0):
    obj_path = Path(obj_path)
    mtl_path = obj_path.with_suffix(".mtl")
    mat = obj_path.stem + "_mat"

    with open(obj_path, "w") as f:
        f.write("# rbxfetch - Roblox mesh v{}\n".format(mesh.version))
        f.write("mtllib {}\n".format(mtl_path.name))
        f.write("o {}\n".format(obj_path.stem))
        for x, y, z in mesh.pos:
            f.write("v {:.6f} {:.6f} {:.6f}\n".format(x * scale, y * scale, z * scale))
        for x, y, z in mesh.nrm:
            f.write("vn {:.6f} {:.6f} {:.6f}\n".format(x, y, z))
        for u, v in mesh.uv:
            f.write("vt {:.6f} {:.6f}\n".format(u, (1.0 - v) if flip_uv else v))
        f.write("usemtl {}\n".format(mat))
        for a, b, c in mesh.faces:
            a, b, c = a + 1, b + 1, c + 1
            f.write("f {0}/{0}/{0} {1}/{1}/{1} {2}/{2}/{2}\n".format(a, b, c))

    with open(mtl_path, "w") as f:
        f.write("newmtl {}\n".format(mat))
        f.write("Kd 1.000 1.000 1.000\nKa 0.000 0.000 0.000\nKs 0.000 0.000 0.000\nd 1.0\nillum 2\n")
        if texture_name:
            f.write("map_Kd {}\n".format(texture_name))
    return obj_path, mtl_path


# --------------------------------------------------------------------------
# Sniffing + driver
# --------------------------------------------------------------------------

def sniff(data):
    if data.startswith(b"version "):
        return "mesh"
    if data.startswith(RBXM_MAGIC) or data.startswith(RBXMX_MAGIC):
        return "model"
    if data.startswith(b"\x89PNG"):
        return "png"
    if data.startswith(b"\xff\xd8\xff"):
        return "jpg"
    if data[:4] == b"RIFF" and data[8:12] == b"WEBP":
        return "webp"
    if data[:3] == b"DDS":
        return "dds"
    if data.lstrip()[:1] == b"{":
        return "json"
    return "bin"


def run(item_id, out_dir, cookie=None, force_bundle=False, flip_uv=True,
        scale=1.0, max_depth=4):
    out = Path(out_dir) / str(item_id)
    out.mkdir(parents=True, exist_ok=True)

    if cookie:
        name, uid = whoami(cookie)
        if name:
            print("[*] authenticated as {} ({})".format(name, uid))
        else:
            sys.stderr.write(
                "[!] cookie rejected - it is expired or malformed. Log out/in on "
                "roblox.com and copy a fresh .ROBLOSECURITY.\n")
    else:
        print("[*] no cookie - anonymous. Assets uploaded in recent years "
              "return 401 without one.")

    print("[*] resolving {}".format(item_id))

    roots = resolve_item(item_id, cookie, force_bundle)
    seen = set()
    queue = [(aid, "root", label, 0) for aid, label in roots]
    meshes, textures = [], {}
    needs_auth = forbidden = 0

    while queue:
        aid, role, label, depth = queue.pop(0)
        if aid in seen or depth > max_depth:
            continue
        seen.add(aid)

        print("[*] fetching {} ({})".format(aid, role))
        try:
            data = fetch_asset(aid, cookie)
        except NeedsAuth as e:
            sys.stderr.write("  ! {}\n".format(e))
            needs_auth += 1
            continue
        except Forbidden as e:
            sys.stderr.write("  ! {}\n".format(e))
            forbidden += 1
            continue
        except Exception as e:
            sys.stderr.write("  ! {}: {}\n".format(aid, e))
            continue

        kind = sniff(data)

        if kind == "model":
            refs = scan_model(data)
            (out / "{}_{}.rbxm".format(label, aid)).write_bytes(data)
            print("  model -> {} referenced asset(s)".format(len(refs)))
            for rid, rrole in sorted(refs.items()):
                queue.append((rid, rrole, label, depth + 1))

        elif kind == "mesh":
            raw = out / "{}_{}.mesh".format(label, aid)
            raw.write_bytes(data)
            try:
                m = parse_mesh(data)
            except Exception as e:
                sys.stderr.write("  ! mesh parse failed for {}: {}\n".format(aid, e))
                continue
            print("  mesh v{}: {} verts / {} tris".format(
                m.version, len(m.pos), len(m.faces)))
            meshes.append((label, aid, m))

        elif kind in ("png", "jpg", "webp", "dds"):
            name = "{}_{}_{}.{}".format(label, role if role != "unknown" else "tex",
                                        aid, kind)
            (out / name).write_bytes(data)
            print("  image -> {}".format(name))
            textures.setdefault(role, name)
            textures.setdefault("_any", name)

        else:
            (out / "{}_{}.{}".format(label, aid, kind)).write_bytes(data)
            print("  saved as .{} (unrecognised)".format(kind))

    tex = textures.get("texture") or textures.get("basecolor") or textures.get("_any")
    written = []
    for label, aid, m in meshes:
        obj, _mtl = write_obj(m, out / "{}_{}.obj".format(label, aid),
                              tex, flip_uv, scale)
        written.append(obj)
        print("[+] wrote {}".format(obj.name))

    if not written:
        if needs_auth and not cookie:
            print("[!] no meshes: {} asset(s) returned 401. Roblox requires a "
                  "logged-in session for these - pass --cookie-file. Any account "
                  "works; you do not need to own the item.".format(needs_auth))
        elif needs_auth:
            print("[!] no meshes: still 401 with a cookie, so the cookie is stale. "
                  "Grab a fresh .ROBLOSECURITY.")
        elif forbidden:
            print("[!] no meshes: {} asset(s) returned 403. These are private or "
                  "distribution-restricted; auth will not open them.".format(forbidden))
        else:
            print("[!] no meshes recovered.")
    else:
        print("\n[done] {} -> import the .obj in Blender with Y-up forward -Z.".format(out))
    return written


def main():
    p = argparse.ArgumentParser(description="Fetch Roblox 3D assets as OBJ + textures.")
    p.add_argument("item_id", type=int, help="catalog item / asset / bundle id")
    p.add_argument("--out", default="./rbx_assets", help="output directory")
    p.add_argument("--cookie", default=os.environ.get("ROBLOSECURITY"),
                   help=".ROBLOSECURITY value (or set $ROBLOSECURITY)")
    p.add_argument("--cookie-file",
                   help="file holding .ROBLOSECURITY - keeps it out of shell history")
    p.add_argument("--bundle", action="store_true", help="treat id as a bundle id")
    p.add_argument("--no-flip-uv", action="store_true",
                   help="keep Roblox's top-down V coordinate")
    p.add_argument("--scale", type=float, default=1.0,
                   help="multiply positions (0.28 = studs to metres)")
    a = p.parse_args()

    try:
        cookie = load_cookie(a.cookie, a.cookie_file)
        run(a.item_id, a.out, cookie, a.bundle, not a.no_flip_uv, a.scale)
    except Exception as e:
        sys.stderr.write("error: {}\n".format(e))
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
