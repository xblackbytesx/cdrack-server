"""Build the demo music folder from demo/library.json.

Every track is a valid FLAC of silence with the real length and real tags,
so CDRack scans, groups and plays it like a ripped CD; no audio is ever
copied. Each file gets a unique sample count, because CDRack recognizes
tracks by their audio (STREAMINFO MD5). Covers come from the Cover Art
Archive, cached in demo/.cache so a rebuild does not fetch them again.
Plain Python 3, no packages.

    python3 demo/build_library.py [--out demo/out/music]
"""

import argparse
import hashlib
import json
import pathlib
import re
import shutil
import struct
import sys
import time
import urllib.error
import urllib.request

HERE = pathlib.Path(__file__).resolve().parent
RATE = 44_100
CHANNELS = 2
BLOCK = 4096
UA = "cdrack-demo-builder/0.1"


def _crc8_table():
    t = []
    for i in range(256):
        c = i
        for _ in range(8):
            c = ((c << 1) ^ 0x07) & 0xFF if c & 0x80 else (c << 1) & 0xFF
        t.append(c)
    return t


def _crc16_table():
    t = []
    for i in range(256):
        c = i << 8
        for _ in range(8):
            c = ((c << 1) ^ 0x8005) & 0xFFFF if c & 0x8000 else (c << 1) & 0xFFFF
        t.append(c)
    return t


CRC8, CRC16 = _crc8_table(), _crc16_table()


def crc8(data):
    c = 0
    for b in data:
        c = CRC8[c ^ b]
    return c


def crc16(data):
    c = 0
    for b in data:
        c = ((c << 8) & 0xFFFF) ^ CRC16[(c >> 8) ^ b]
    return c


def coded_number(n):
    """FLAC's UTF-8-like frame number."""
    if n < 0x80:
        return bytes([n])
    if n < 0x800:
        return bytes([0xC0 | n >> 6, 0x80 | n & 0x3F])
    if n < 0x10000:
        return bytes([0xE0 | n >> 12, 0x80 | n >> 6 & 0x3F, 0x80 | n & 0x3F])
    return bytes([0xF0 | n >> 18, 0x80 | n >> 12 & 0x3F, 0x80 | n >> 6 & 0x3F, 0x80 | n & 0x3F])


def frame(number, samples):
    if samples == BLOCK:
        head = b"\xff\xf8" + bytes([0xC9, 0x18]) + coded_number(number)  # 4096 samples, 44.1 kHz, L/R, 16 bit
    else:
        head = b"\xff\xf8" + bytes([0x79, 0x18]) + coded_number(number) + struct.pack(">H", samples - 1)
    body = head + bytes([crc8(head)]) + b"\x00\x00\x00" * CHANNELS  # one CONSTANT 0 subframe per channel
    return body + struct.pack(">H", crc16(body))


ZEROS = bytes(1 << 22)


def silence_md5(samples):
    h = hashlib.md5()
    left = samples * CHANNELS * 2
    while left:
        n = min(left, len(ZEROS))
        h.update(ZEROS[:n])
        left -= n
    return h.digest()


def metadata_block(kind, payload, last):
    return bytes([(0x80 if last else 0) | kind]) + len(payload).to_bytes(3, "big") + payload


def write_flac(path, samples, tags):
    info = struct.pack(">HH", BLOCK, BLOCK) + b"\x00" * 6  # frame sizes: unknown
    info += ((RATE << 44) | ((CHANNELS - 1) << 41) | (15 << 36) | samples).to_bytes(8, "big")
    info += silence_md5(samples)
    vendor = b"cdrack demo"
    comments = [f"{k}={v}".encode() for k, v in tags if v not in (None, "")]
    vc = struct.pack("<I", len(vendor)) + vendor + struct.pack("<I", len(comments))
    vc += b"".join(struct.pack("<I", len(c)) + c for c in comments)
    out = bytearray(b"fLaC")
    out += metadata_block(0, info, False)
    out += metadata_block(4, vc, False)
    out += metadata_block(1, bytes(1024), True)
    full, rest = divmod(samples, BLOCK)
    full_frames = [frame(i, BLOCK) for i in range(full)]
    for f in full_frames:
        out += f
    if rest:
        out += frame(full, rest)
    path.write_bytes(bytes(out))


def safe(name):
    name = re.sub(r'[/\\:*?"<>|]+', "-", name).strip(" .")
    return name or "_"


def fetch_cover(album, cache):
    dest = cache / f"{album['release_group']}.jpg"
    if dest.exists():
        return dest
    for url in (
        f"https://coverartarchive.org/release-group/{album['release_group']}/front-500",
        f"https://coverartarchive.org/release/{album['release']}/front-500",
    ):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": UA})
            with urllib.request.urlopen(req, timeout=60) as r:
                data = r.read()
            dest.write_bytes(data)
            time.sleep(0.5)
            return dest
        except urllib.error.HTTPError as e:
            if e.code != 404:
                print(f"  cover {url}: HTTP {e.code}", file=sys.stderr)
        except OSError as e:
            print(f"  cover {url}: {e}", file=sys.stderr)
    print(f"  no cover for {album['artist']} - {album['title']}", file=sys.stderr)
    return None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", default=str(HERE / "out" / "music"))
    ap.add_argument("--cache", default=str(HERE / ".cache" / "covers"))
    args = ap.parse_args()
    out, cache = pathlib.Path(args.out), pathlib.Path(args.cache)
    cache.mkdir(parents=True, exist_ok=True)
    if out.exists():
        shutil.rmtree(out)
    lib = json.loads((HERE / "library.json").read_text(encoding="utf-8"))
    used = set()
    total = 0
    for album in lib["albums"]:
        folder = out / safe(album["artist"]) / safe(f"{album['title']} ({album['year']})" if album["year"] else album["title"])
        folder.mkdir(parents=True)
        discs = album["discs"]
        for d, disc in enumerate(discs, 1):
            for n, (title, length_ms) in enumerate(disc["tracks"], 1):
                samples = max(round(length_ms * RATE / 1000), BLOCK)
                # Unique per file (identity is the audio), and no last
                # frame shorter than 16 samples.
                while samples in used or 0 < samples % BLOCK < 16:
                    samples += 1
                used.add(samples)
                name = f"{d}-{n:02d} {safe(title)}.flac" if len(discs) > 1 else f"{n:02d} {safe(title)}.flac"
                write_flac(folder / name, samples, [
                    ("TITLE", title),
                    ("ARTIST", album["artist"]),
                    ("ALBUMARTIST", album["artist"]),
                    ("ALBUM", album["title"]),
                    ("DATE", album["year"]),
                    ("GENRE", album["genre"]),
                    ("TRACKNUMBER", n),
                    ("TRACKTOTAL", len(disc["tracks"])),
                    ("DISCNUMBER", d),
                    ("DISCTOTAL", len(discs)),
                    ("DISCSUBTITLE", disc.get("title")),
                    ("MUSICBRAINZ_RELEASEGROUPID", album["release_group"]),
                    ("MUSICBRAINZ_ALBUMID", album["release"]),
                    # The credited artists' ids: the demo's artists count as
                    # matched, so its recommendations have somewhere to start.
                    *(("MUSICBRAINZ_ARTISTID", i) for i in album.get("artist_ids", [])),
                    *(("MUSICBRAINZ_ALBUMARTISTID", i) for i in album.get("artist_ids", [])),
                    # Silence measures as -inf; give it a plausible value so
                    # no ReplayGain job runs on the demo.
                    ("REPLAYGAIN_TRACK_GAIN", "-8.20 dB"),
                    ("REPLAYGAIN_TRACK_PEAK", "0.988525"),
                    ("REPLAYGAIN_ALBUM_GAIN", "-8.20 dB"),
                    ("REPLAYGAIN_ALBUM_PEAK", "0.988525"),
                    ("COMMENT", "CDRack demo library: silent audio, real tags"),
                ])
                total += 1
        cover = fetch_cover(album, cache)
        if cover:
            shutil.copyfile(cover, folder / "cover.jpg")
    print(f"{len(lib['albums'])} albums, {total} tracks in {out}")


if __name__ == "__main__":
    main()
