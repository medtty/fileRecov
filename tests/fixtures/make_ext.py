#!/usr/bin/env python3
"""Makes ext4.img.z and ext3.img.z: small volumes with files deleted the way Linux does it.

Needs e2fsprogs (mke2fs, debugfs), no root. debugfs can't delete exactly like the kernel,
so this first puts the inode table and folder blocks in the journal, as the kernel does
when files are written, then deletes the files and wipes what the kernel wipes.

    make_ext.py OUTPUT_FOLDER
"""

import os
import re
import subprocess
import sys
import tempfile
import zlib

BS = 1024


def content(name, size):
    """The same text in tests/ext.rs."""
    head = b"\xff\xd8\xff\xe0" if name.endswith(".jpg") else b""
    lines = b"".join(b"%s %06d\n" % (name.encode(), i) for i in range(size // 8))
    return (head + lines)[:size]


FILES = {
    "keep.txt": 500,
    "Docs/report.txt": 9000,
    "Docs/big.bin": 400000,
    "Docs/lost.bin": 5000,
    "Docs/Trip/beach.jpg": 30000,
}
GONE = ["Docs/report.txt", "Docs/big.bin", "Docs/lost.bin", "Docs/Trip/beach.jpg"]


def make(kind, out):
    with tempfile.TemporaryDirectory() as tmp:
        img = os.path.join(tmp, "disk.img")

        def debugfs(*commands):
            script = os.path.join(tmp, "commands")
            with open(script, "w") as f:
                f.write("\n".join(commands) + "\n")
            r = subprocess.run(
                ["debugfs", "-w", "-f", script, img], capture_output=True, text=True, check=True
            )
            errors = [l for l in r.stderr.splitlines() if not l.startswith("debugfs 1")]
            if errors:
                sys.exit("\n".join(errors))
            return "\n".join(l for l in r.stdout.splitlines() if not l.startswith("debugfs:"))

        def numbers(command):
            return [int(b) for b in debugfs(command).split() if b.isdigit()]

        def patch(block, data):
            with open(img, "r+b") as f:
                f.seek(block * BS)
                f.write(data)

        root = os.path.join(tmp, "root")
        for name, size in FILES.items():
            path = os.path.join(root, name)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "wb") as f:
                f.write(content(name, size))
        subprocess.run(
            ["mke2fs", "-q", "-t", kind, "-b", str(BS), "-g", "2048", "-N", "128", "-J", "size=1", "-d", root]
            + [img, "4M"],
            check=True,
        )

        def stat(name):
            s = debugfs("stat /" + name)
            ino = int(re.search(r"Inode: (\d+)", s).group(1))
            index = re.findall(r"\((?:IND|DIND|ETB\d+)\):(\d+)", s)
            return ino, [int(b) for b in index]

        debugfs(*(f"sif /{name} generation {1000 + k}" for k, name in enumerate(FILES)))
        # holes in the big file: more pieces than fit in the inode
        debugfs(*(f"punch /Docs/big.bin {k} {k + 4}" for k in range(20, 380, 40)))
        inodes = {name: stat(name) for name in list(FILES) + ["Docs", "Docs/Trip"]}

        # one transaction with every folder, index and inode table block
        blocks = set()
        for name in ["", "Docs", "Docs/Trip"]:
            blocks.update(numbers("blocks /" + name))
        for ino, index in inodes.values():
            blocks.update(index)
            blocks.add(int(re.search(r"at block (\d+)", debugfs(f"imap <{ino}>")).group(1)))
        blocks = sorted(blocks)
        data = os.path.join(tmp, "blocks")
        with open(img, "rb") as f, open(data, "wb") as o:
            for b in blocks:
                f.seek(b * BS)
                o.write(f.read(BS))
        opened = "jo -c -v 3" if kind == "ext4" else "jo"
        debugfs(opened, "jw -b " + ",".join(map(str, blocks)) + " " + data, "jc")
        debugfs("jr")

        lost = numbers("blocks /Docs/lost.bin")
        debugfs(*(f"rm /{n}" for n in GONE), "rmdir /Docs/Trip")
        for name in GONE + ["Docs/Trip"]:
            ino, index = inodes[name]
            empty = [0xF30A, 4] if kind == "ext4" else [0, 0]
            fields = [f"sif <{ino}> size 0"]
            slots = [*range(12), "IND", "DIND", "TIND"]
            fields += [f"sif <{ino}> block[{k}] {v}" for k, v in zip(slots, empty + [0] * 13)]
            debugfs(*fields)
            for b in index:
                patch(b, bytes(BS))
        # the names, which current kernels wipe
        docs = numbers("blocks /Docs")[0]
        with open(img, "rb") as f:
            f.seek(docs * BS)
            folder = bytearray(f.read(BS))
        p = 0
        while p < BS:
            size, name = int.from_bytes(folder[p + 4 : p + 6], "little"), folder[p + 6]
            if folder[p + 7] != 0xDE:
                used = (8 + name + 3) // 4 * 4
                folder[p + used : p + size] = bytes(size - used)
            p += size
        patch(docs, folder)
        # two of the blocks belong to someone else now
        debugfs(f"setb {lost[1]} 2")
        patch(lost[1], b"#" * 2 * BS)

        with open(img, "rb") as f, open(os.path.join(out, kind + ".img.z"), "wb") as o:
            o.write(zlib.compress(f.read(), 9))


for k in ("ext4", "ext3"):
    make(k, sys.argv[1])
