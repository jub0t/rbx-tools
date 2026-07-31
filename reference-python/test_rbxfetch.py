import os, random, struct, sys, tempfile
import lz4.block
import rbxfetch as R

ok = True
def check(name, cond, extra=""):
    global ok
    print(("PASS " if cond else "FAIL ") + name + ((" :: " + extra) if extra and not cond else ""))
    if not cond: ok = False

# ---- 1. LZ4 round-trip against the reference implementation ----------------
random.seed(7)
cases = [
    b"",
    b"hello world",
    b"MeshId" * 200,
    b"rbxassetid://1234567890" + b"\x00" * 500 + b"rbxassetid://9876543210",
    bytes(random.getrandbits(8) for _ in range(5000)),
    (b"ABCDEFGH" * 4000),
]
for i, raw in enumerate(cases):
    comp = lz4.block.compress(raw, store_size=False)
    got = R.lz4_decompress(comp, len(raw))
    check("lz4 case %d (len=%d)" % (i, len(raw)), got == raw,
          "got %d bytes, want %d" % (len(got), len(raw)))

# ---- 2. rbxm chunk walk + PROP name association ---------------------------
def make_prop_chunk(prop, value, compress=True):
    payload = struct.pack("<I", 0) + struct.pack("<I", len(prop)) + prop.encode()
    payload += b"\x01" + struct.pack("<I", len(value)) + value.encode()
    if compress:
        blob = lz4.block.compress(payload, store_size=False)
        return b"PROP" + struct.pack("<II", len(blob), len(payload)) + b"\x00"*4 + blob
    return b"PROP" + struct.pack("<II", 0, len(payload)) + b"\x00"*4 + payload

rbxm = b"<roblox!" + b"\x89\xff\x0d\x0a\x1a\x0a" + b"\x00"*18
rbxm += make_prop_chunk("MeshId", "rbxassetid://111111111", compress=True)
rbxm += make_prop_chunk("TextureID", "rbxassetid://222222222", compress=False)
rbxm += make_prop_chunk("NormalMap", "http://www.roblox.com/asset/?id=333333333")
rbxm += b"END\x00" + struct.pack("<II", 0, 0) + b"\x00"*4

check("rbxm magic sniff", R.sniff(rbxm) == "model", R.sniff(rbxm))
refs = R.scan_model(rbxm)
check("rbxm finds 3 refs", len(refs) == 3, str(refs))
check("MeshId role",   refs.get(111111111) == "mesh",    str(refs))
check("TextureID role",refs.get(222222222) == "texture", str(refs))
check("NormalMap role",refs.get(333333333) == "normal",  str(refs))

# ---- 3. mesh v1.01 (ASCII) ------------------------------------------------
v1 = b"version 1.01\n1\n"
v1 += b"[0,0,0][0,1,0][0,0,0][1,0,0][0,1,0][1,0,0][0,0,1][0,1,0][0,1,0]"
m = R.parse_mesh(v1)
check("v1 verts", len(m.pos) == 3, repr(m))
check("v1 faces", m.faces == [(0,1,2)], repr(m.faces))
check("v1 pos[1]", m.pos[1] == (1.0,0.0,0.0), str(m.pos))

v100 = v1.replace(b"1.01", b"1.00")
m100 = R.parse_mesh(v100)
check("v1.00 halves coords", m100.pos[1] == (0.5,0.0,0.0), str(m100.pos))

# ---- 4. mesh v2.00 (binary, 40-byte vertex with RGBA) ---------------------
def make_v2(nv=3, nf=1, vsize=40):
    b = b"version 2.00\n"
    b += struct.pack("<HBB", 12, vsize, 12)
    b += struct.pack("<II", nv, nf)
    for i in range(nv):
        b += struct.pack("<3f", float(i), float(i)*2, 0.0)      # pos
        b += struct.pack("<3f", 0.0, 1.0, 0.0)                  # normal
        b += struct.pack("<3f", i*0.25, 0.75, 0.0)              # uv (u,v,w)
        if vsize == 40:
            b += bytes([255,255,255,255])
    for _ in range(nf):
        b += struct.pack("<3I", 0, 1, 2)
    return b

m2 = R.parse_mesh(make_v2())
check("v2 verts", len(m2.pos) == 3, repr(m2))
check("v2 pos[2]", m2.pos[2] == (2.0,4.0,0.0), str(m2.pos))
check("v2 uv[1]", abs(m2.uv[1][0]-0.25) < 1e-6 and abs(m2.uv[1][1]-0.75) < 1e-6, str(m2.uv))
check("v2 faces", m2.faces == [(0,1,2)], str(m2.faces))
m2b = R.parse_mesh(make_v2(vsize=36))
check("v2 vsize=36 works", len(m2b.pos) == 3 and m2b.pos[2] == (2.0,4.0,0.0), repr(m2b))

# ---- 5. mesh v4.00 with LOD trimming --------------------------------------
def make_v4(nv=6, nf=4, nlods=3):
    b = b"version 4.00\n"
    b += struct.pack("<HH", 24, 0)          # hdr size, lodType
    b += struct.pack("<II", nv, nf)         # verts, faces
    b += struct.pack("<HH", nlods, 0)       # numLODs, numBones
    b += struct.pack("<I", 0)               # boneNamesBufferSize
    b += struct.pack("<HBB", 0, 0, 0)       # numSubsets, numHQLods, unused
    for i in range(nv):
        b += struct.pack("<3f", float(i), 0.0, 0.0)
        b += struct.pack("<3f", 0.0, 1.0, 0.0)
        b += struct.pack("<2f", i*0.1, 0.5)
        b += bytes([0,0,0,0]) + bytes([255,255,255,255])
    for i in range(nf):
        b += struct.pack("<3I", i % nv, (i+1) % nv, (i+2) % nv)
    b += struct.pack("<3I", 0, 2, 4)        # LOD offsets: LOD0 = faces[0:2]
    return b

m4 = R.parse_mesh(make_v4())
check("v4 header size 24 parsed", len(m4.pos) == 6, repr(m4))
check("v4 keeps only LOD0 (2 tris)", len(m4.faces) == 2, str(m4.faces))
check("v4 uv is 2-float", abs(m4.uv[3][0]-0.3) < 1e-6, str(m4.uv[:4]))

# ---- 6. OBJ writing -------------------------------------------------------
d = tempfile.mkdtemp()
obj, mtl = R.write_obj(m2, os.path.join(d, "thing.obj"), "thing_tex.png")
txt = open(obj).read()
check("obj has 3 v lines", txt.count("\nv ") == 3, txt)
check("obj 1-based faces", "f 1/1/1 2/2/2 3/3/3" in txt, txt)
check("obj flips V", "vt 0.250000 0.250000" in txt, txt)
check("mtl references texture", "map_Kd thing_tex.png" in open(mtl).read())
check("obj declares mtllib", "mtllib thing.mtl" in txt)

# ---- 7. sniffing ----------------------------------------------------------
check("png sniff", R.sniff(b"\x89PNG\r\n\x1a\n") == "png")
check("jpg sniff", R.sniff(b"\xff\xd8\xff\xe0") == "jpg")
check("mesh sniff", R.sniff(b"version 4.00\n") == "mesh")
check("xml model sniff", R.sniff(b"<roblox xmlns") == "model")

print("\n" + ("ALL TESTS PASSED" if ok else "SOME TESTS FAILED"))
sys.exit(0 if ok else 1)
