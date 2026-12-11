#!/usr/bin/env python3
"""Checks that map lookups and direct hashes compute ahash's hash inline, and shows how close LLVM is to not doing so.

usage: check.py [PROFILE...]   (default: release lto)

For each configuration in CONFIGS and each cargo profile, builds `inline_check` (src/main.rs) and walks the binary. From
each site, every function reached through calls, jumps and pointers must avoid ahash's functions, except those in
ALLOWED. A site that reaches one fails the check. The sites are the map functions (std and hashbrown maps with integer,
tuple, string, byte and (String, u32) keys, each used from several functions) and the direct hashes, where application
code calls `hash_one` itself. Calling the map's own lookup is fine: that call costs no latency, and the hash is inside
it. A call inside the hasher is not: its state goes through memory.

An indirect call can only reach a function whose address is taken, so those must not reach ahash either. This covers
growing a map, where hashbrown calls the hasher through a `dyn Fn`.

LLVM's inlining remarks give the score of inlining `hash_one` for each key type, in two roles: `direct`, where
application code calls it, and `get`, where it is inside hashbrown's `HashMap::get`. A score is LLVM's cost against the
limit at the caller with the least room, both without LLVM's last-call bonus. A call that LLVM must inline, such as one
with `#[inline(always)]`, scores `always`. The bonus inlines a callee with a single call site whatever its cost, so a
score over its limit is a call that stays once the callee has a second call site. The second table gives the same for
inlining `HashMap::get` into each map site. The walk allows that call, so its scores are for information.
The walk reports what the binary actually does. The key is an argument at these sites, so the scores are for a key that
is not a known constant, and a constant key can make the hash cheaper to inline.

Needs x86_64, GNU objdump and c++filt.
"""
import bisect
import math
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))

# Fixed flags, so that the result does not depend on the machine's CPU. Each maps a name to (rustc flags, the hasher
# those flags select, which the walk checks).
CONFIGS = {
    "x86-64": ("-C target-cpu=x86-64", "fallback"),
    # (SSSE3 selects the single `alignr` in `shift_in_byte`. Without it, the SSE2 form is used.)
    "aes": ("-C target-feature=+ssse3,+aes", "AES"),
    # (With VAES, rustc also enables AVX and AVX2.)
    "vaes": ("-C target-feature=+ssse3,+aes,+vaes", "AES"),
}

# The fallback's code for more than 16 bytes, outlined on purpose: inlined, it would push every string hash over the
# limit.
ALLOWED = {"ahash::fallback_hash::write_over_16"}

# The key types of the sites in src/main.rs: each is a map kind, and a direct kind in `direct` named `hash_<kind>`.
KINDS = ("u64", "u32", "pair", "str", "bytes", "str_u32")
# The `hash_one` key type of each kind, in KINDS' order.
KEYS = ["&u64", "&u32", "&(u64, u32)", "&str", "&[u8]", "&(String, u32)"]

# A call, or a jump of any kind, to a fixed address.
BRANCH = re.compile(r"(?:(?:bnd|notrack|data16|rex\S*|lock|addr32) )*(?:call|j[a-z]+)\s+([0-9a-f]+)\b")
# The address an instruction refers to relative to its own.
RELATIVE = re.compile(r"\(%rip\).*# ([0-9a-f]+)")

# LLVM's remark that it did or did not inline `callee` into `caller`, with the cost and limit it compared. A call that
# LLVM always or never inlines has no limit, and its cost is `always` or `never`.
REMARK = re.compile(
    r"inline \(\w+\): '(\S+)' (?:not )?inlined into '(\S+)'.*?\(cost=(-?\d+|always|never)(?:, threshold=(-?\d+))?\)")
# LLVM subtracts this from the cost of a callee with a single call site, which LLVM then inlines whatever the cost.
# The scores add it back.
LAST_CALL_BONUS = 15000
# `hash_one` on a `RandomState<T>`, through the `BuildHasher` impl. The group is the type of the value hashed, the key.
# (The `T` of the state is not part of the key. Its `<...>` is skipped, so `Vec<u8>` in it does not stop the match.)
HASH_ONE = re.compile(
    r"^<ahash::random_state::RandomState(?:<.+?>)?(?: as core::hash::BuildHasher)?>::hash_one::<(.*)>$")
# The callers that give the two roles of `hash_one`: a direct call from src/main.rs, and hashbrown's `HashMap::get`.
ROLES = {
    "direct": re.compile(r"^inline_check::direct::hash_\w+$"),
    "get": re.compile(r"^<?hashbrown::map::HashMap<.*>>?::get(::<.*>)?$"),
}
# `HashMap::get` of a hashbrown map, as called from a map site: the group is the type `get` takes, which is the key's.
GET = re.compile(r"^<?hashbrown::map::HashMap<.*>>?::get::<(.*)>$")
# The map sites in src/main.rs: a lookup function for each map type, named `<std or hb>_<kind>::<function>`.
SITE = re.compile(r"^inline_check::(?:std|hb)_\w+::\w+$")


def build(config, profile):
    """Builds the crate with the flags of `config` and `profile`. Returns the binary's path and the compiler's messages,
    which hold LLVM's remarks."""
    flags, _ = CONFIGS[config]
    # (`-C remark=inline` leaves the code as it is. Debug info would change it, so none is added, and the remarks name
    # functions without source lines.)
    env = dict(os.environ, RUSTFLAGS=f"{flags} -C remark=inline", CARGO_TERM_COLOR="never")
    # (Each configuration has its own target directory, so switching between them rebuilds nothing.)
    env["CARGO_TARGET_DIR"] = os.path.join(HERE, "target", config)
    # (When nothing needs building, cargo repeats the messages of the build that made the binary.)
    result = subprocess.run(["cargo", "build", "--quiet", "--profile", profile], cwd=HERE, env=env,
                            stderr=subprocess.PIPE, text=True)
    if result.returncode != 0:
        sys.exit("".join(line + "\n" for line in result.stderr.split("\n") if " inline (" not in line))
    release = "release" if profile == "release" else profile
    return os.path.join(env["CARGO_TARGET_DIR"], release, "inline_check"), result.stderr


def plain_name(name):
    """Returns `name` without the disambiguators rustc adds to tell same-named items apart: `[hash]` and `::h`."""
    return re.sub(r"\[[0-9a-f]+\]|::h[0-9a-f]{16}$", "", name)


def room(score):
    """Returns how far below its limit a score's cost is. It is infinite for `always` and negative infinite for `never`,
    so that the least room is the one that can fail."""
    cost, limit = score
    if cost == "always":
        return math.inf
    if cost == "never":
        return -math.inf
    return limit - cost


def describe(score):
    """Returns `cost / limit (room left)` for a score, or `always` or `never` for a call LLVM forces either way."""
    cost, limit = score
    if cost in ("always", "never"):
        return cost
    return f"{cost} / {limit} ({limit - cost})"


def scores(messages):
    """Returns {(caller, callee): (cost, limit)} from LLVM's remarks, with the last-call bonus taken off. The cost is
    `always` or `never`, with no limit, for a call LLVM forces. Where LLVM decided one pair several times, the decision
    with the least room is kept."""
    remarks = [m.groups() for m in map(REMARK.search, messages.split("\n")) if m]
    assert remarks, "found no inlining remarks in the compiler's messages"
    symbols = sorted({symbol for r in remarks for symbol in r[:2]})
    demangled = subprocess.run(["c++filt"], input="\n".join(symbols), capture_output=True, text=True, check=True)
    names = dict(zip(symbols, map(plain_name, demangled.stdout.split("\n"))))
    found = {}
    for callee, caller, cost, limit in remarks:
        if cost in ("always", "never"):
            score = cost, None
        else:
            cost, limit = int(cost), int(limit)
            # (A cost this far below zero can only come from the bonus.)
            if cost < -LAST_CALL_BONUS // 2:
                cost += LAST_CALL_BONUS
            score = cost, limit
        edge = names[caller], names[callee]
        if edge not in found or room(score) < room(found[edge]):
            found[edge] = score
    return found


def role_scores(found):
    """Returns {(role, key type): (cost, limit)} for inlining `hash_one`, at the caller with the least room in each
    role, or (`always`, None) where LLVM must inline it. The roles are those of ROLES."""
    scores = {}
    for (caller, callee), score in found.items():
        m = HASH_ONE.match(callee)
        if not m:
            continue
        key = m.group(1).replace("alloc::string::", "").replace("alloc::vec::", "")
        for role, pattern in ROLES.items():
            if not pattern.match(caller):
                continue
            best = scores.get((role, key))
            if best is None or room(score) < room(best):
                scores[role, key] = score
    # Each role has a site for every key type in src/main.rs, so a missing score means the remarks did not cover it.
    missing = {(role, key) for role in ROLES for key in KEYS} - scores.keys()
    assert not missing, f"found no inlining score of hash_one for {sorted(missing)}"
    return scores


def lookup_scores(found):
    """Returns {key type: (cost, limit)} for inlining `HashMap::get` into a map site, at the site with the least room
    for each key type. The key types are those of KEYS."""
    scores = {}
    for (caller, callee), score in found.items():
        m = GET.match(callee)
        if not m or not SITE.match(caller):
            continue
        key = "&" + m.group(1).replace("alloc::string::", "").replace("alloc::vec::", "")
        if key not in scores or room(score) < room(scores[key]):
            scores[key] = score
    missing = set(KEYS) - scores.keys()
    assert not missing, f"found no inlining score of HashMap::get for {sorted(missing)}"
    return scores


def score_of(found, path_to):
    """Returns the score of the last call in `path_to`, as the suffix of its FAIL line, or "" if LLVM gave none."""
    if len(path_to) < 2:
        return ""
    caller, callee = path_to[-2].removeprefix("(by pointer) "), path_to[-1]
    score = found.get((caller, callee))
    if score is None:
        # The caller in the binary may have been inlined into another function after LLVM's remark on this call, so
        # take the callee's decision with the least room.
        candidates = [s for (_, f), s in found.items() if f == callee]
        score = min(candidates, key=room, default=None)
    return f"  [{describe(score)}]" if score is not None else ""


def cell(score):
    """Returns the `describe` of a score, or a dash without one."""
    return "-" if score is None else describe(score)


def print_table(rows):
    """Prints `rows`, a list of lists of text with a header row, with each column padded to its widest entry."""
    widths = [max(map(len, column)) for column in zip(*rows)]
    for row in rows:
        print("  ".join(text.ljust(width) for text, width in zip(row, widths)).rstrip())


def report(profiles, scores_by_build, lookups_by_build):
    """Prints, for each configuration, a table of `hash_one`'s scores with a column per role and profile, then a table
    of the scores of inlining `HashMap::get` into the map sites, with a column per profile. Both have a row per key
    type."""
    print("\nRoles: direct, application code calls hash_one; get, hash_one inside hashbrown's HashMap::get.")
    for config, (flags, _) in CONFIGS.items():
        columns = [(role, profile) for role in ROLES for profile in profiles]
        print(f"\n{config} ({flags}): LLVM's cost / limit (room left) for inlining hash_one")
        rows = [["key", *(f"{role} {profile}" for role, profile in columns)]]
        for key in KEYS:
            rows.append([key, *(cell(scores_by_build[config, profile].get((role, key))) for role, profile in columns)])
        print_table(rows)
        print(f"\n{config} ({flags}): LLVM's cost / limit (room left) for inlining HashMap::get into a map site")
        rows = [["key", *profiles]]
        for key in KEYS:
            rows.append([key, *(cell(lookups_by_build[config, profile].get(key)) for profile in profiles)])
        print_table(rows)


def objdump(*args):
    """Returns the lines of GNU objdump's output for `args`."""
    return subprocess.run(["objdump", *args], capture_output=True, text=True, check=True).stdout.split("\n")


class Binary:
    """The symbols, code and pointers of the binary at `path`, read with objdump."""

    def __init__(self, path):
        # Pointers in the data, such as those of the GOT and of vtables: {where: address or external name}.
        self.pointers = {}
        for line in objdump("-R", path):
            m = re.match(r"^([0-9a-f]+)\s+R_X86_64_\w+\s+(\S+)", line)
            if m:
                target = re.match(r"\*ABS\*\+0x([0-9a-f]+)$", m.group(2))
                self.pointers[int(m.group(1), 16)] = int(target.group(1), 16) if target else m.group(2)
        # (A linker may use compact relocations instead, which are not listed here.)
        assert any(isinstance(p, int) for p in self.pointers.values()), f"found no pointers in the data of {path}"
        self.names, self.code, current = {}, {}, None
        for line in objdump("-d", "-C", "--no-show-raw-insn", path):
            m = re.match(r"^([0-9a-f]+) <(.*)>:$", line)
            if m:
                current = int(m.group(1), 16)
                self.names[current] = plain_name(m.group(2))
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
        """Returns the functions in the binary that `f` calls, jumps to, or takes the address of."""
        found = {}
        for instruction in self.code[f]:
            m = BRANCH.match(instruction)
            if m:
                # (A jump may land in the middle of another function, so the target is the last start at or before it.)
                found[self.starts[bisect.bisect_right(self.starts, int(m.group(1), 16)) - 1]] = True
                continue
            m = RELATIVE.search(instruction)
            if m:
                address = int(m.group(1), 16)
                found[self.pointers.get(address, address)] = True
        return [g for g in found if g in self.names and g != f]


def is_ahash(name):
    """Returns whether `name` is one of ahash's functions, or Hash/Hasher code instantiated for its hashers. Map
    functions that only have ahash's RandomState as a type parameter are not."""
    bare = name.lstrip("<")
    return "ahash::" in name and not bare.startswith(("hashbrown::", "std::collections::"))


def check(path, found, hasher):
    """Prints each site of the binary at `path` that reaches an ahash function outside ALLOWED, with the score of its
    last call, and a summary. Returns whether there were none. `found` is the `scores` of the build, and `hasher` the
    one its configuration selects."""
    binary = Binary(path)
    names = binary.names
    # (The fallback's code for more than 16 bytes is outlined, so it is always in the binary when the fallback is used.)
    actual = "fallback" if any("ahash::fallback_hash::" in n for n in names.values()) else "AES"
    assert actual == hasher, f"{path} has the {actual} hasher, but its configuration selects the {hasher} hasher"
    sites = sorted((n, a) for a, n in names.items()
                   if re.match(r"inline_check::\w+::\w+$", n) and not n.endswith("::keep"))
    # (Identical functions are merged, so the std and hashbrown sites may share one name.)
    for kind in KINDS:
        assert any(f"_{kind}::get" in n for n, _ in sites), f"no {kind} map sites in {path}"
        assert f"inline_check::direct::hash_{kind}" in names.values(), f"no direct {kind} site in {path}"
    # `main` takes the address of every site. If one is missing, the walk has missed other addresses too.
    missed = [n for n, a in sites if a not in binary.address_taken]
    assert not missed, f"did not find where the addresses of {missed} are taken in {path}"
    roots = [(a, n) for n, a in sites]
    roots += sorted((a, f"(by pointer) {names[a]}") for a in binary.address_taken - {a for _, a in sites})
    failures = 0
    for root, label in roots:
        # Depth-first search for an ahash function. `path_to` is how the root reaches it.
        stack, seen = [(root, [label])], {root}
        while stack:
            f, path_to = stack.pop()
            if is_ahash(names[f]) and names[f] not in ALLOWED:
                failures += 1
                print(f"FAIL {path_to[0]}" + "".join("\n    -> " + n for n in path_to[1:]) + score_of(found, path_to))
                continue
            for g in binary.references[f]:
                if g not in seen:
                    seen.add(g)
                    stack.append((g, path_to + [names[g]]))
    print(f"{path}: {hasher} hasher, {len(sites)} sites, {len(roots) - len(sites)} others, {failures} calls into ahash")
    return failures == 0


def main():
    profiles = sys.argv[1:] or ["release", "lto"]
    ok, scores_by_build, lookups_by_build = True, {}, {}
    for config, (_, hasher) in CONFIGS.items():
        for profile in profiles:
            path, messages = build(config, profile)
            found = scores(messages)
            ok &= check(path, found, hasher)
            scores_by_build[config, profile] = role_scores(found)
            lookups_by_build[config, profile] = lookup_scores(found)
    report(profiles, scores_by_build, lookups_by_build)
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
