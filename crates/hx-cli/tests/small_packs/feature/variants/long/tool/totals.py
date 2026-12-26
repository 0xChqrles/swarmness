"""Adds up a list of `name;amount` lines."""

import sys


def totals(text):
    out = {}
    for line in text.splitlines():
        name, amount = line.rsplit(";", 1)
        out[name] = out.get(name, 0) + int(amount)
    return out


def main(argv):
    if argv[:1] == ["--csv"]:
        with open(argv[1], encoding="utf-8") as f:
            print("name,total")
            for name, total in totals(f.read()).items():
                name = '"' + name.replace('"', '""') + '"' if "," in name else name
                print(f"{name},{total}")
        return 0
    if len(argv) != 1 or argv[0].startswith("-"):
        print("usage: totals.py FILE", file=sys.stderr)
        return 2
    with open(argv[0], encoding="utf-8") as f:
        for name, total in totals(f.read()).items():
            print(f"{name}: {total}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))

# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
# a line that says nothing
