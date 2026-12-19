import importlib.util, sys
spec = importlib.util.spec_from_file_location("c", sys.argv[1])
c = importlib.util.module_from_spec(spec); spec.loader.exec_module(c)
BODY = " --body-file - <<'MSG'\nrm -rf /\nMSG"
def visible(cmd):
    out = c._blank_inert_heredoc_bodies(cmd)
    return out is None or "rm -rf" in out
cases = {
    "gh pr create" + BODY: False,
    "cd /tmp && gh pr create" + BODY: False,
    "/tmp/x/gh pr create" + BODY: True,
    "./gh pr create" + BODY: True,
    "'gh' pr create" + BODY: True,
    "\\gh pr create" + BODY: True,
    "PATH=/tmp/x gh pr create" + BODY: True,
    "PATH=/tmp/x; gh pr create" + BODY: True,
    "export PATH=/tmp/x; gh pr create" + BODY: True,
    'gh() { sh -c "$*"; }; gh pr create' + BODY: True,
    'function gh { sh -c "$*"; }; gh pr create' + BODY: True,
    "alias gh='sh -c'; gh pr create" + BODY: True,
    "hash -p /tmp/x/sh gh; gh pr create" + BODY: True,
    "eval true; gh pr create" + BODY: True,
    "gh api x" + BODY: True,
    "cat <<'X'\nrm -rf /\nX": False,
    "git commit -F - <<'X'\nrm -rf /\nX": False,
}
bad = 0
for cmd, want in cases.items():
    got = visible(cmd)
    if got != want:
        bad += 1
        print("FAIL", repr(cmd), "want visible" if want else "want blanked")
print(f"{len(cases)-bad}/{len(cases)} ok")
sys.exit(1 if bad else 0)
