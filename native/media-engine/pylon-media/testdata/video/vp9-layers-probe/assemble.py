# Writes the layered VP9 test clip from the probe's frames.jsonl: three parts, as a video node
# forwards a Chromium L3T3_KEY webcam to one viewer.
#   A: a key picture's three layer frames, then the top layer (spatial 2) alone;
#   B: a later key picture cut to its lowest layer, then spatial 0 alone (a viewer moved down);
#   C: a later key picture's three layer frames again, then spatial 2 alone (the switch up).
# Usage: python3 assemble.py <frames.jsonl> <out.vp9layers> <A key index> <B key index> <C key index> <pictures per part>
# Format (little-endian): "PYLNVP9L", u32 version 1, u32 picture count; per picture: u32 RTP
# timestamp, u8 layer count; per layer frame: u8 spatial, u8 temporal, u8 key (1 or 0), u32 length,
# the frame's bytes (the bare VP9 frame, as the sender's transform had it).
import base64, json, struct, sys

frames_path, out_path = sys.argv[1], sys.argv[2]
a, b, c, per_part = (int(x) for x in sys.argv[3:7])
rows = [json.loads(line[6:]) for line in open(frames_path) if line.startswith("FRAME ")]
pictures, order = {}, []
for row in rows:
    if row["ts"] not in pictures:
        pictures[row["ts"]] = []
        order.append(row["ts"])
    pictures[row["ts"]].append(row)

def layers(index, keep):
    picture = pictures[order[index]]
    chosen = [f for f in picture if keep(f["spatial"])]
    assert chosen, f"picture {index} has none of the layers wanted"
    return order[index], chosen

out = []
for key, key_layers, after in [(a, (0, 1, 2), 2), (b, (0,), 0), (c, (0, 1, 2), 2)]:
    first = layers(key, lambda s: s in key_layers)
    assert first[1][0]["type"] == "key" and [f["spatial"] for f in first[1]] == list(key_layers), first
    out.append(first)
    for i in range(key + 1, key + per_part):
        out.append(layers(i, lambda s: s == after))

blob = bytearray(b"PYLNVP9L" + struct.pack("<II", 1, len(out)))
for ts, chosen in out:
    blob += struct.pack("<IB", ts, len(chosen))
    for f in chosen:
        data = base64.b64decode(f["data"])
        blob += struct.pack("<BBBI", f["spatial"], f["temporal"], 1 if f["type"] == "key" else 0, len(data)) + data
open(out_path, "wb").write(blob)
for ts, chosen in out:
    print(ts, [(f["spatial"], f["temporal"], f["type"], f["width"], f["height"]) for f in chosen])
print(len(blob), "bytes,", len(out), "pictures")
