#!/usr/bin/env python3
"""Checks that map lookups compute ahash's hash inline, with no call into ahash.

usage: check.py [PROFILE...]   (default: release lto)

Builds this crate (src/main.rs: std and hashbrown maps with integer, tuple, string and byte keys, each used from several
functions) with each cargo profile, then follows every reference to a function, from each site, in the binary. A site
fails if it reaches any ahash function other than ALLOWED. Calling the map's own lookup is fine: that call costs no
latency, and the hash is inside it. A call inside the hasher is not: its state goes through memory.

An indirect call can only reach a function whose address is taken, so those must not reach ahash either. (This covers
growing a map, where hashbrown calls the hasher through a `dyn Fn`.)

RUSTFLAGS defaults to `-C target-cpu=native`. Which hasher that selects is printed: native normally has AES, and
`-C target-cpu=x86-64` checks the fallback. Needs x86_64 and GNU objdump.
"""
import bisect
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))

# The fallback hasher's code for more than 16 bytes, outlined on purpose: Inlined, it would make every string
# hash too big to inline.
ALLOWED = {"ahash::fallback_hash::write_over_16"}

# A call, or a jump of any kind, to a fixed address.
BRANCH = re.compile(r"(?:(?:bnd|notrack|data16|rex\S*|lock|addr32) )*(?:call|j[a-z]+)\s+([0-9a-f]+)\b")
# The address an instruction refers to relative to its own.
RELATIVE = re.compile(r"\(%rip\).*# ([0-9a-f]+)")


def build(profile):
    env = dict(os.environ)
    env.setdefault("RUSTFLAGS", "-C target-cpu=native")
    subprocess.run(["cargo", "build", "--quiet", "--profile", profile], cwd=HERE, env=env, check=True)
    target = env.get("CARGO_TARGET_DIR", os.path.join(HERE, "target"))
    return os.path.join(target, "release" if profile == "release" else profile, "inline_check")


def objdump(*args):
    return subprocess.run(["objdump", *args], capture_output=True, text=True, check=True).stdout.split("\n")


class Binary:
    def __init__(self, path):
        # Pointers in the data, such as those of the GOT and of vtables: {where: address or external name}.
        self.pointers = {}
        for line in objdump("-R", path):
            m = re.match(r"^([0-9a-f]+)\s+R_X86_64_\w+\s+(\S+)", line)
            if m:
                target = re.match(r"\*ABS\*\+0x([0-9a-f]+)$", m.group(2))
                self.pointers[int(m.group(1), 16)] = int(target.group(1), 16) if target else m.group(2)
        # (Compact relocations, which a linker may use instead, are not listed.)
        assert any(isinstance(p, int) for p in self.pointers.values()), f"found no pointers in the data of {path}"
        self.names, self.code, current = {}, {}, None
        for line in objdump("-d", "-C", "--no-show-raw-insn", path):
            m = re.match(r"^([0-9a-f]+) <(.*)>:$", line)
            if m:
                current = int(m.group(1), 16)
                self.names[current] = re.sub(r"::h[0-9a-f]{16}$", "", m.group(2))
                self.code[current] = []
            elif current is not None and re.match(r"^\s+[0-9a-f]+:\t", line):
                self.code[current].append(line.split("\t", 1)[1].strip())
        self.starts = sorted(self.names)
        # Functions called through the PLT are outside the binary.
        self.references = {f: [] if "@plt" in self.names[f] else self.find_references(f) for f in self.starts}
        self.address_taken = {p for p in self.pointers.values() if p in self.names}
        for f in self.starts:
            for instruction in self.code[f]:
                m = RELATIVE.search(instruction)
                if m and instruction.startswith("lea") and int(m.group(1), 16) in self.names:
                    self.address_taken.add(int(m.group(1), 16))

    def find_references(self, f):
        """The functions in the binary that `f` calls, jumps to, or gets the address of."""
        found = {}
        for instruction in self.code[f]:
            m = BRANCH.match(instruction)
            if m:
                # (A jump may be into the middle of another function.)
                found[self.starts[bisect.bisect_right(self.starts, int(m.group(1), 16)) - 1]] = True
                continue
            m = RELATIVE.search(instruction)
            if m:
                address = int(m.group(1), 16)
                found[self.pointers.get(address, address)] = True
        return [g for g in found if g in self.names and g != f]


def is_ahash(name):
    """ahash's own functions, and Hash/Hasher code instantiated for ahash's hashers. Map functions that merely
    have ahash's RandomState as a type parameter are not."""
    bare = name.lstrip("<")
    return "ahash::" in name and not bare.startswith(("hashbrown::", "std::collections::"))


def check(path):
    binary = Binary(path)
    names = binary.names
    sites = sorted((n, a) for a, n in names.items() if re.match(r"inline_check::\w+::\w+$", n) and not n.endswith("::keep"))
    # (Identical functions are merged, so the std and hashbrown sites may share one name.)
    for kind in ("u64", "u32", "pair", "str", "bytes"):
        assert any(f"_{kind}::get" in n for n, _ in sites), f"no {kind} sites in {path}"
    # `main` takes the address of every site, so if one is missing, this has missed other addresses too.
    missed = [n for n, a in sites if a not in binary.address_taken]
    assert not missed, f"did not find where the addresses of {missed} are taken in {path}"
    roots = [(a, n) for n, a in sites]
    roots += sorted((a, f"(by pointer) {names[a]}") for a in binary.address_taken - {a for _, a in sites})
    failures = 0
    for root, label in roots:
        # Depth-first search for an ahash function; `path_to` is how the root reaches it.
        stack, seen = [(root, [label])], {root}
        while stack:
            f, path_to = stack.pop()
            if is_ahash(names[f]) and names[f] not in ALLOWED:
                failures += 1
                print(f"FAIL {path_to[0]}" + "".join("\n    -> " + n for n in path_to[1:]))
                continue
            for g in binary.references[f]:
                if g not in seen:
                    seen.add(g)
                    stack.append((g, path_to + [names[g]]))
    # (The fallback never leaves the binary without a trace: Its code for more than 16 bytes is outlined.)
    hasher = "fallback" if any("ahash::fallback_hash::" in n for n in names.values()) else "AES"
    print(f"{path}: {hasher} hasher, {len(sites)} sites, {len(roots) - len(sites)} others, {failures} calls into ahash")
    return failures == 0


def main():
    profiles = sys.argv[1:] or ["release", "lto"]
    ok = all([check(build(p)) for p in profiles])
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
