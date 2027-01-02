#!/usr/bin/env python3
"""Private-data guard. Exit 0 = clean, 1 = hits listed (location only, never the text).

  check-private.py                 every tracked file outside public-exclude.txt
  check-private.py --staged        what the next commit adds, and its author
  check-private.py --message FILE  a commit message
  check-private.py --push REMOTE   every commit a push would publish (git feeds the refs on stdin)

A hit is a personal home path, an email address, or a listed private name, in
text or in a path. --staged also refuses images and other binary files: nothing
can read them for private data. Approve one in tools/verify/layout-allow.txt.

The private names are not in the repository: that would publish them. Put one
name per line (case-insensitive, `#` starts a comment) in the first of
  $RAYDO_PRIVATE_NAMES, ~/.config/acos/private-names.txt,
  <main checkout>/.cache/private-names.txt
Without that file the name check does not run, and the script says so.
"""
import fnmatch
import os
import re
import subprocess
import sys

HOME = re.compile(rb"/(?:home|Users)/(?!(?:user|you|agent|u|x|replaced|somebody|recents|pushed|index)\b)[A-Za-z0-9_.-]+")
EMAIL = re.compile(
    rb"[A-Za-z0-9._%+-]+@(?!(?:[A-Za-z0-9-]+\.)*example\.)(?:[A-Za-z0-9-]+\.)+"
    rb"(?!(?:so|service|js|example|invalid|test|minigbm|local)\b)[A-Za-z]{2,}"
)
PUBLIC_EMAIL = re.compile(rb"^(?:noreply|git)@|@users\.noreply\.github\.com$", re.I)
ZERO = re.compile(r"^0+$")


def git(*args, stdin=None):
    return subprocess.run(["git", "-c", "core.quotePath=false", *args], input=stdin, stdout=subprocess.PIPE, check=True).stdout


def load_names():
    main_root = os.path.dirname(git("rev-parse", "--path-format=absolute", "--git-common-dir").decode().strip())
    for path in (
        os.environ.get("RAYDO_PRIVATE_NAMES"),
        os.path.expanduser("~/.config/raydo/private-names.txt"),
        os.path.expanduser("~/.config/acos/private-names.txt"),
        os.path.join(main_root, ".cache/private-names.txt"),
    ):
        if path and os.path.isfile(path):
            with open(path, "rb") as f:
                names = [n.strip() for n in f if n.strip() and not n.startswith(b"#")]
            if not names:
                sys.exit(f"check-private: {path} lists no names")
            return re.compile(b"|".join(re.escape(n) for n in names), re.I)
    print("check-private: WARNING: private names were not checked: no private-names.txt (see --help)", file=sys.stderr)
    return None


NAMES = None
hits = set()


def scan(where, data, emails=True):
    if HOME.search(data):
        hits.add(f"home path: {where}")
    if emails and any(not PUBLIC_EMAIL.search(m) for m in EMAIL.findall(data)):
        hits.add(f"email address: {where}")
    if NAMES and NAMES.search(data):
        hits.add(f"private name: {where}")


def scan_path(path):
    if HOME.search(b"/" + path):
        hits.add("home path in a file name")
    if any(not PUBLIC_EMAIL.search(m) for m in EMAIL.findall(path)):
        hits.add("email address in a file name")
    if NAMES and NAMES.search(path):
        hits.add("private name in a path: " + NAMES.sub(b"***", path).decode("utf8", "replace"))


def scan_diff(diff, prefix=""):
    """Scan the added lines and the paths of a `git diff -U0` text."""
    path, line, in_hunk = b"?", 0, False
    for row in diff.split(b"\n"):
        if row.startswith(b"diff --git "):
            in_hunk = False
        elif not in_hunk and row.startswith((b"+++ b/", b"rename to ")):
            path = row.split(b" ", 2)[-1] if row.startswith(b"rename") else row[6:]
            path = path.rstrip(b"\t")
            scan_path(path)
        elif row.startswith(b"@@ "):
            in_hunk = True
            line = int(re.search(rb"\+(\d+)", row).group(1))
        elif in_hunk and row.startswith(b"+"):
            name = (NAMES.sub(b"***", path) if NAMES else path).decode("utf8", "replace")
            scan(f"{prefix}{name}:{line}", row[1:], path != b"THIRD_PARTY_NOTICES.md")
            line += 1


def scan_names(names):
    for path in names.split(b"\0"):
        if path:
            scan_path(path)


def scan_identity(where, ident):
    if (NAMES and NAMES.search(ident)) or any(not PUBLIC_EMAIL.search(m) for m in EMAIL.findall(ident)):
        hits.add(f"private name or email in the {where} (set user.name / user.email to your GitHub noreply address)")


def check_tree():
    tracked = set(git("ls-files", "-z").split(b"\0")) - {b""}
    excluded = set(git("ls-files", "-z", "-ci", "-X", "tools/verify/public-exclude.txt").split(b"\0"))
    if not tracked - excluded:
        sys.exit("check-private: no tracked files to check")
    for path in sorted(tracked - excluded):
        scan_path(path)
        if os.path.islink(path):
            data = os.fsencode(os.readlink(path))
        elif os.path.isfile(path):
            with open(path, "rb") as f:
                data = f.read()
        else:
            continue
        name = path.decode("utf8", "replace")
        emails = b"\0" not in data and path != b"THIRD_PARTY_NOTICES.md"
        for number, row in enumerate(data.split(b"\n"), 1):
            scan(f"{name}:{number}", row, emails)


def check_staged():
    scan_names(git("diff", "--cached", "--name-only", "--no-renames", "--diff-filter=d", "-z"))
    scan_diff(git("diff", "--cached", "-U0", "--no-color", "--no-ext-diff", "--src-prefix=a/", "--dst-prefix=b/"))
    allowed = []
    if os.path.isfile("tools/verify/layout-allow.txt"):
        with open("tools/verify/layout-allow.txt") as f:
            allowed = [g.strip() for g in f if g.strip() and not g.startswith("#")]
    for row in git("diff", "--cached", "--numstat", "-M100%", "--diff-filter=AM", "-z").split(b"\0"):
        if row.startswith(b"-\t-\t"):
            path = row[4:].decode("utf8", "replace")
            scan_path(row[4:])
            if not any(fnmatch.fnmatchcase(path, g) for g in allowed):
                hits.add(f"binary file, cannot be checked: {path}")
    for who in ("AUTHOR", "COMMITTER"):
        scan_identity(who.lower(), git("var", f"GIT_{who}_IDENT"))


def check_message(path):
    with open(path, "rb") as f:
        text = f.read().split(b"\n# ------------------------ >8 ------------------------", 1)[0]
    for number, row in enumerate(text.split(b"\n"), 1):
        if not row.startswith(b"#"):
            scan(f"commit message:{number}", row)


def check_push(remote):
    for row in sys.stdin.read().splitlines():
        local_ref, local_sha, remote_ref, _ = row.split()
        if ZERO.match(local_sha):
            continue
        scan_path(remote_ref.encode())
        if git("cat-file", "-t", local_sha).strip() == b"tag":
            scan(f"tag {remote_ref}", git("cat-file", "tag", local_sha))
        commits = git("rev-list", local_sha, "--not", f"--remotes={remote}").decode().split()
        for sha in commits:
            short = sha[:9]
            scan_identity(f"author or committer of {short}", git("log", "-1", "--format=%an %ae %cn %ce", sha))
            scan(f"message of {short}", git("log", "-1", "--format=%B", sha))
            scan_names(git("show", "--name-only", "--no-renames", "--diff-filter=d", "--format=", "-z",
                           "--diff-merges=first-parent", sha))
            scan_diff(
                git("show", "-U0", "--format=", "--no-color", "--no-ext-diff", "--diff-merges=first-parent",
                    "--src-prefix=a/", "--dst-prefix=b/", sha),
                f"{short} ",
            )


def main(args):
    global NAMES
    if args[:1] in (["-h"], ["--help"]):
        print(__doc__)
        return
    os.chdir(git("rev-parse", "--show-toplevel").decode().strip())
    NAMES = load_names()
    if not args:
        check_tree()
    elif args == ["--staged"]:
        check_staged()
    elif len(args) == 2 and args[0] == "--message":
        check_message(args[1])
    elif len(args) == 2 and args[0] == "--push":
        check_push(args[1])
    else:
        sys.exit(__doc__)
    if hits:
        for hit in sorted(hits)[:50]:
            print(f"check-private: {hit}", file=sys.stderr)
        sys.exit(f"check-private: {len(hits)} private-data hit(s)")
    print("check-private: ok")


main(sys.argv[1:])
