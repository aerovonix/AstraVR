"""Decode / encode Vital's VST3 state chunk (VC2! + XML + JUCE base64) <-> preset JSON."""
import re, struct, json

ALPHA = ".ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+"
DEC = {c: i for i, c in enumerate(ALPHA)}


def juce_b64_decode(s):
    n, data = s.split(".", 1)
    n = int(n)
    acc, pos = 0, 0
    for ch in data:
        if ch in DEC:
            acc |= DEC[ch] << pos
            pos += 6
    return acc.to_bytes((pos + 7) // 8, "little")[:n]


def juce_b64_encode(b):
    acc = int.from_bytes(b, "little")
    nbits = len(b) * 8
    out = []
    for pos in range(0, nbits, 6):
        out.append(ALPHA[(acc >> pos) & 63])
    return f"{len(b)}." + "".join(out)


def split_state(raw):
    assert raw[:4] == b"VC2!", raw[:4]
    size = struct.unpack("<I", raw[4:8])[0]
    xml = raw[8:8 + size].decode("utf-8")
    return xml


def state_to_json(raw):
    xml = split_state(raw)
    m = re.search(r"<IComponent>([^<]*)</IComponent>", xml)
    blob = juce_b64_decode(m.group(1))
    i = blob.find(b"{")
    j = blob.rfind(b"}")
    return xml, blob, i, j, json.loads(blob[i:j + 1].decode("utf-8"))


def json_to_state(xml, blob, i, j, js):
    body = json.dumps(js, separators=(",", ":")).encode("utf-8")
    # layout: VstW(16) | 'CcnK' BE size-of-rest @20 | FBCh header ... | BE chunk size @172 | JSON | tail
    assert blob[16:20] == b"CcnK" and i == 176, "unexpected Vital state layout"
    tail = blob[j + 1:]
    newblob = bytearray(blob[:i] + body + tail)
    struct.pack_into(">I", newblob, 172, len(body) + len(tail))
    struct.pack_into(">I", newblob, 20, len(newblob) - 24)
    newblob = bytes(newblob)
    newxml = re.sub(r"<IComponent>[^<]*</IComponent>", "<IComponent>" + juce_b64_encode(newblob) + "</IComponent>", xml)
    xb = newxml.encode("utf-8")
    return b"VC2!" + struct.pack("<I", len(xb)) + xb
