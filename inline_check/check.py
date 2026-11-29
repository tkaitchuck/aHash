#!/usr/bin/env python3
"""Checks that map lookups compute ahash's hash inline, with no call into ahash.

usage: check.py [PROFILE...]   (default: release lto)

Builds this crate (src/main.rs: std and hashbrown maps with integer, tuple, string and byte keys, each used from several
functions) with each cargo profile, then follows every call reachable from each site in the binary. A site fails if it
reaches any ahash function other than ALLOWED. Calling the map's own lookup is fine: that call costs no latency, and the
hash is inside it. A call inside the hasher is not: its state goes through memory.

RUSTFLAGS defaults to `-C target-cpu=native`. Needs x86_64 and GNU objdump.
"""
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))

# The fallback hasher's code for more than 16 bytes, outlined on purpose: Inlined, it would make every string
# hash too big to inline.
ALLOWED = {"ahash::fallback_hash::write_over_16", "ahash::fallback_hash::write_data_over_16"}


def build(profile):
    env = dict(os.environ)
    env.setdefault("RUSTFLAGS", "-C target-cpu=native")
    subprocess.run(["cargo", "build", "--quiet", "--profile", profile], cwd=HERE, env=env, check=True)
    target = env.get("CARGO_TARGET_DIR", os.path.join(HERE, "target"))
    return os.path.join(target, "release" if profile == "release" else profile, "inline_check")


def disassemble(binary):
    """Returns ({address: name}, {address: [instruction]}), resolving calls through the GOT to their targets."""
    got = {}
    for line in subprocess.run(["objdump", "-R", binary], capture_output=True, text=True, check=True).stdout.split("\n"):
        m = re.match(r"^([0-9a-f]+)\s+R_X86_64_\w+\s+(\S+)", line)
        if m:
            target = re.match(r"\*ABS\*\+0x([0-9a-f]+)$", m.group(2))
            got[int(m.group(1), 16)] = int(target.group(1), 16) if target else m.group(2)
    names, code, current = {}, {}, None
    dis = subprocess.run(["objdump", "-d", "-C", "--no-show-raw-insn", binary], capture_output=True, text=True, check=True)
    for line in dis.stdout.split("\n"):
        m = re.match(r"^([0-9a-f]+) <(.*)>:$", line)
        if m:
            current = int(m.group(1), 16)
            names[current] = re.sub(r"::h[0-9a-f]{16}$", "", m.group(2))
            code[current] = []
        elif current is not None and re.match(r"^\s+[0-9a-f]+:\t", line):
            code[current].append(line.split("\t", 1)[1].strip())
    return names, code, got


def callees(f, code, got):
    """Addresses (or external names) that `f` calls or tail-jumps to."""
    out, loaded = [], {}
    for ins in code[f]:
        m = re.match(r"mov\s+0x[0-9a-f]+\(%rip\),%(\w+)\s+# ([0-9a-f]+)", ins)
        if m:
            loaded[m.group(1)] = got.get(int(m.group(2), 16))
        m = re.match(r"(?:call|jmp)\s+([0-9a-f]+) <", ins)
        if m and int(m.group(1), 16) in code and int(m.group(1), 16) != f:
            out.append(int(m.group(1), 16))
            continue
        m = re.match(r"(?:call|jmp)\s+\*0x[0-9a-f]+\(%rip\)\s+# ([0-9a-f]+)", ins)
        if m:
            out.append(got.get(int(m.group(1), 16)))
            continue
        m = re.match(r"(?:call|jmp)\s+\*%(\w+)$", ins)
        if m:
            out.append(loaded.get(m.group(1)))
    return [c for c in dict.fromkeys(out) if c is not None]


def is_ahash(name):
    """ahash's own functions, and Hash/Hasher code instantiated for ahash's hashers. Map functions that merely
    have ahash's RandomState as a type parameter are not."""
    bare = name.lstrip("<")
    return "ahash::" in name and not bare.startswith(("hashbrown::", "std::collections::"))


def check(binary):
    names, code, got = disassemble(binary)
    sites = sorted((n, a) for a, n in names.items() if re.match(r"inline_check::\w+::\w+$", n) and not n.endswith("::keep"))
    # (Identical functions are merged, so the std and hashbrown sites may share one name.)
    for kind in ("u64", "pair", "str", "bytes"):
        assert any(f"_{kind}::get" in n for n, _ in sites), f"no {kind} sites in {binary}"
    failures = 0
    for site, address in sites:
        # Depth-first search for an ahash function; `path` is how the site reaches it.
        stack, seen, found = [(address, [site])], {address}, []
        while stack:
            f, path = stack.pop()
            for g in callees(f, code, got):
                if not isinstance(g, int):
                    continue  # A function outside the binary, e.g. bcmp.
                name = names[g]
                if is_ahash(name) and name not in ALLOWED:
                    found.append(path + [name])
                elif g not in seen:
                    seen.add(g)
                    stack.append((g, path + [name]))
        for path in found:
            failures += 1
            print(f"FAIL {site}: calls " + "\n    -> ".join(path[1:]))
    print(f"{binary}: {len(sites)} sites, {failures} calls into ahash")
    return failures == 0


def main():
    profiles = sys.argv[1:] or ["release", "lto"]
    ok = all([check(build(p)) for p in profiles])
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
