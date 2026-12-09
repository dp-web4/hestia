#!/usr/bin/env python3
"""Slice 2 of #1763: stage a release as the operator, install it with the root helper under --destdir.

No root, no systemd. The "daemon" is a small HTTP server that answers MCP `initialize` with whatever
build the fake restart command last wrote, so the helper's health check, its success path and its
rollback are all exercised end to end. Run from anywhere: python3 deploy/system/system_deploy_test.py
"""
import http.server
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", ".."))
STAGE = os.path.join(HERE, "hestia-system-stage.py")
INSTALL = os.path.join(HERE, "hestia-system-install.py")

failures = 0


def check(name, cond, detail=""):
    global failures
    print(("ok  : " if cond else "FAIL: ") + name + ("" if cond else f"  {detail}"))
    failures += 0 if cond else 1


def run(*args, **kw):
    return subprocess.run([sys.executable, *args], capture_output=True, text=True, **kw)


class Daemon(http.server.BaseHTTPRequestHandler):
    state_file = None

    def do_POST(self):
        self.rfile.read(int(self.headers.get("Content-Length", "0") or 0))
        try:
            build = open(self.state_file, encoding="utf-8").read().strip()
        except OSError:
            build = ""
        body = json.dumps({"jsonrpc": "2.0", "id": 1, "result": {
            "serverInfo": {"name": "hestia", "version": f"0.3.0 ({build})"}}}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *a):
        pass


def fake_binary(path, build):
    with open(path, "w") as f:
        f.write(f"#!/bin/sh\necho 'hestia 0.3.0 ({build})'\n")
    os.chmod(path, 0o755)


def stage(tmp, build):
    binary = os.path.join(tmp, f"hestia-{build}")
    fake_binary(binary, build)
    out = run(STAGE, "--repo", REPO, "--binary", binary, "--out", os.path.join(tmp, "staged"))
    assert out.returncode == 0, out.stderr
    digest = [ln.split()[-1] for ln in out.stdout.splitlines() if ln.startswith("manifest sha256")][0]
    return os.path.join(tmp, "staged", build), digest, out.stdout


def main():
    tmp = tempfile.mkdtemp(prefix="hestia-sysdeploy-")
    os.chmod(tmp, 0o755)
    dest = os.path.join(tmp, "root")
    state = os.path.join(tmp, "daemon-build")
    for d in ("opt/hestia", "var/lib/hestia", "usr/local/bin"):
        os.makedirs(os.path.join(dest, d), mode=0o755)
    for d in (dest, os.path.join(dest, "opt"), os.path.join(dest, "usr"), os.path.join(dest, "usr/local"),
              os.path.join(dest, "var"), os.path.join(dest, "var/lib")):
        os.chmod(d, 0o755)
    Daemon.state_file = state
    srv = http.server.HTTPServer(("127.0.0.1", 0), Daemon)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    with open(os.path.join(dest, "opt/hestia/endpoint"), "w") as f:
        f.write(f"http://127.0.0.1:{srv.server_address[1]}/mcp\n")

    bin_path = os.path.join(dest, "usr/local/bin/hestia")
    # restart = "the service starts whatever binary is installed now"
    restart_ok = f"{bin_path} --version | sed -e 's/.*(//' -e 's/).*//' > {state}"

    def install(bundle, digest, *extra, restart=restart_ok):
        return run(INSTALL, bundle, "--expect", digest, "--destdir", dest,
                   "--restart-cmd", restart, "--ready-secs", "4", *extra)

    # ---- stage
    b1, d1, out1 = stage(tmp, "v0.4.0-rc.1-1-gaaaaaaa")
    m1 = json.load(open(os.path.join(b1, "MANIFEST.json")))
    check("stage: lists the binary, an engine and each member's gate files",
          "bin/hestia" in {r["path"] for r in m1["files"]}
          and any(r["path"].startswith("shared.builds/") for r in m1["files"])
          and {"antigravity", "claude-code", "codex", "gemini", "kimi"} <= set(m1["members"]), m1["members"])
    check("stage: prints the digest and the sudo command", d1 in out1 and "sudo hestia-system-install" in out1)
    again = run(STAGE, "--repo", REPO, "--binary", os.path.join(tmp, "hestia-v0.4.0-rc.1-1-gaaaaaaa"),
                "--out", os.path.join(tmp, "staged"))
    check("stage: never rewrites a staged bundle in place", again.returncode != 0 and "already exists" in again.stderr)

    # ---- refusals change nothing
    r = install(b1, "0" * 64, "--apply")
    check("install: a manifest that is not the reviewed one is refused",
          r.returncode == 1 and "not the one reviewed" in r.stderr and not os.path.exists(bin_path), r.stderr)
    plan = install(b1, d1)
    check("install: without --apply it verifies, prints the plan and changes nothing",
          plan.returncode == 0 and "nothing changed" in plan.stdout and not os.path.exists(bin_path), plan.stdout + plan.stderr)
    no_restart_override = run(INSTALL, b1, "--expect", d1, "--restart-cmd", "true")
    check("install: --restart-cmd is refused outside --destdir", no_restart_override.returncode == 2)

    tampered_dir = os.path.join(tmp, "tampered")
    shutil.copytree(b1, tampered_dir)
    hook = os.path.join(tampered_dir, "hooks", "claude-code", "pre_tool_use.py")
    with open(hook, "a") as f:
        f.write("# changed after review\n")
    r = install(tampered_dir, d1, "--apply")
    check("install: a file changed after review is refused before anything moves",
          r.returncode == 1 and "does not match the manifest" in r.stderr and not os.path.exists(bin_path), r.stderr)

    extra_dir = os.path.join(tmp, "extra")
    shutil.copytree(b1, extra_dir)
    with open(os.path.join(extra_dir, "hooks", "codex", "smuggled.py"), "w") as f:
        f.write("print('x')\n")
    os.chmod(os.path.join(extra_dir, "hooks", "codex", "smuggled.py"), 0o755)
    r = install(extra_dir, d1, "--apply")
    check("install: an unlisted file is refused", r.returncode == 1 and "does not list" in r.stderr, r.stderr)

    gw_dir = os.path.join(tmp, "groupwritable")
    shutil.copytree(b1, gw_dir)
    os.chmod(os.path.join(gw_dir, "bin", "hestia"), 0o775)
    r = install(gw_dir, d1, "--apply")
    check("install: a group-writable entry is refused", r.returncode == 1 and "writable" in r.stderr, r.stderr)

    link_dir = os.path.join(tmp, "symlinked")
    shutil.copytree(b1, link_dir)
    victim = os.path.join(link_dir, "hooks", "kimi", "witness.py")
    os.unlink(victim)
    os.symlink("/etc/hostname", victim)
    r = install(link_dir, d1, "--apply")
    check("install: a symlink inside the bundle is refused", r.returncode == 1 and "symlink" in r.stderr, r.stderr)

    # ---- first install
    r = install(b1, d1, "--apply")
    check("install: the first release installs, restarts and answers as its build",
          r.returncode == 0 and "DEPLOYED none -> v0.4.0-rc.1-1-gaaaaaaa" in r.stdout, r.stdout + r.stderr)
    hooks = os.path.join(dest, "opt/hestia/hooks")
    check("install: /opt/hestia/hooks is a link to this build's gate files",
          os.readlink(hooks).startswith("hooks.builds/v0.4.0-rc.1-1-gaaaaaaa.")
          and os.path.isfile(os.path.join(hooks, "claude-code", "pre_tool_use.py")))
    first_tree = os.readlink(hooks)
    check("install: /opt/hestia/shared is a link to a NEW tree of the engine build",
          os.readlink(os.path.join(dest, "opt/hestia/shared")).startswith(f"shared.builds/{m1['engine_digest']}."))
    gate = os.path.join(hooks, "antigravity", "pre_tool_use.py")
    check("install: gate files are not writable by group or others", (os.stat(gate).st_mode & 0o022) == 0)
    cb = json.load(open(os.path.join(dest, "var/lib/hestia/current-build.json")))
    cc = [m for m in cb["members"] if m["member"] == "claude-code"][0]
    check("install: the daemon's deploy record names this build and the STABLE gate paths",
          cb["build_id"] == "v0.4.0-rc.1-1-gaaaaaaa"
          and all(f["path"].startswith(os.path.join(dest, "opt/hestia/hooks/claude-code/")) for f in cc["files"])
          and "hooks.builds" not in json.dumps(cb)
          and all(f["path"].startswith(os.path.join(dest, "opt/hestia/shared/")) for f in cb["shared_engine"]), cb)
    rec = json.load(open(os.path.join(dest, "opt/hestia/releases/installed.json")))
    check("install: the release is recorded with the reviewed manifest digest",
          rec["build"] == "v0.4.0-rc.1-1-gaaaaaaa" and rec["manifest_sha256"] == d1, rec)

    # ---- a second release whose daemon never comes up: everything goes back
    b2, d2, _ = stage(tmp, "v0.4.0-rc.2-1-gbbbbbbb")
    r = install(b2, d2, "--apply", restart="echo broken > " + state)
    check("rollback: a daemon that does not answer as the new build fails the deploy",
          r.returncode == 1 and "did not answer as v0.4.0-rc.2" in r.stderr, r.stdout + r.stderr)
    out = subprocess.run([bin_path, "--version"], capture_output=True, text=True).stdout
    check("rollback: the previous binary is back", "v0.4.0-rc.1-1-gaaaaaaa" in out, out)
    check("rollback: the gate files link points at the previous build again",
          os.readlink(hooks) == first_tree)
    rec2 = json.load(open(os.path.join(dest, "opt/hestia/releases/installed.json")))
    check("rollback: the record still names the previous build", rec2["build"] == "v0.4.0-rc.1-1-gaaaaaaa", rec2)
    cb2 = json.load(open(os.path.join(dest, "var/lib/hestia/current-build.json")))
    check("rollback: the daemon's deploy record is the previous build's again",
          cb2["build_id"] == "v0.4.0-rc.1-1-gaaaaaaa", cb2.get("build_id"))

    # ---- the same release, healthy this time
    r = install(b2, d2, "--apply")
    check("install: the second release installs over the first",
          r.returncode == 0 and "DEPLOYED v0.4.0-rc.1-1-gaaaaaaa -> v0.4.0-rc.2-1-gbbbbbbb" in r.stdout, r.stdout + r.stderr)

    second_tree = os.readlink(hooks)
    # ---- a gate file someone made writable fails the post-install check, and rolls back
    b3, d3, _ = stage(tmp, "v0.4.0-rc.3-1-gccccccc")
    loosen = f"chmod 0777 {dest}/opt/hestia/hooks/codex/witness.py; {restart_ok}"
    r = install(b3, d3, "--apply", restart=loosen)
    check("guarantee 1: a writable gate file after install fails the deploy and rolls back",
          r.returncode == 1 and "not protected" in r.stderr and os.readlink(hooks) == second_tree,
          r.stdout + r.stderr)

    # ---- review of #1788 (mcnugget-claude): a bundle file swapped AFTER verification is refused,
    # with nothing live changed. The swap is made between verify_bundle and apply, in process.
    import importlib.util
    spec = importlib.util.spec_from_file_location("hsi", INSTALL)
    hsi = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(hsi)
    live_hooks = os.readlink(hooks)
    live_bin = open(bin_path, "rb").read()
    paths = hsi.Paths(dest)
    restart_cmd = ["sh", "-c", restart_ok]
    elsewhere = os.path.join(tmp, "elsewhere.py")
    with open(elsewhere, "w") as fh:
        fh.write("print('not the reviewed gate')\n")

    def swap_case(build, swap):
        b, d, _ = stage(tmp, build)
        bundle, m, listed = hsi.verify_bundle(b, d, dest)
        swap(b)
        try:
            hsi.apply(paths, bundle, m, listed, restart_cmd, 4, dest)
            return "installed"
        except hsi.Failed as e:
            return str(e)

    def swap_hook(b):
        f = os.path.join(b, "hooks", "claude-code", "pre_tool_use.py")
        with open(f, "a") as fh:
            fh.write("# swapped after review\n")

    def swap_bin(b):
        fake_binary(os.path.join(b, "bin", "hestia"), "v9.9.9-evil")

    def swap_symlink(b):
        f = os.path.join(b, "hooks", "codex", "witness.py")
        os.unlink(f)
        os.symlink(elsewhere, f)

    for label, build, fn in (("a gate file", "v0.4.0-rc.4-1-gddddddd", swap_hook),
                             ("the binary", "v0.4.0-rc.5-1-geeeeeee", swap_bin),
                             ("a file swapped for a symlink", "v0.4.0-rc.6-1-gfffffff", swap_symlink)):
        out = swap_case(build, fn)
        check(f"TOCTOU: {label} changed after verification is refused, nothing live changed",
              "nothing live was changed" in out and os.readlink(hooks) == live_hooks
              and open(bin_path, "rb").read() == live_bin and not os.path.lexists(bin_path + ".staged"), out)

    # A stray module in the LIVE engine tree is never carried into a release: the engine is installed
    # into a new tree, so the next release's gates cannot import it.
    engine_dir = os.path.realpath(os.path.join(dest, "opt/hestia/shared"))
    stray = os.path.join(engine_dir, "stray_module.py")
    with open(stray, "w") as fh:
        fh.write("print('imported by every gate')\n")
    os.chmod(stray, 0o644)
    b7, d7, _ = stage(tmp, "v0.4.0-rc.7-1-g1111111")
    r = install(b7, d7, "--apply")
    new_engine = os.path.realpath(os.path.join(dest, "opt/hestia/shared"))
    check("engine: a stray file in the live engine tree is not in the next release's engine",
          r.returncode == 0 and new_engine != engine_dir
          and not os.path.exists(os.path.join(new_engine, "stray_module.py")), r.stdout + r.stderr)
    os.unlink(stray)
    live_hooks = os.readlink(hooks)

    # ---- Nova's re-review of #1788 at 1832226f: an existing engine directory was reused without
    # proving it and its ancestry write-protected. Each of the four probes, and the control.
    builds = os.path.join(dest, "opt/hestia/shared.builds")
    shared_link = os.path.join(dest, "opt/hestia/shared")

    def engine_files_protected(tree):
        return all((os.lstat(os.path.join(tree, f)).st_mode & 0o022) == 0 for f in os.listdir(tree)) \
            and (os.lstat(tree).st_mode & 0o022) == 0

    # (control) a normal 0755 engine directory under a 0755 store: the release installs.
    bc, dc, _ = stage(tmp, "v0.4.0-rc.13-1-g6666666")
    r = install(bc, dc, "--apply")
    check("Nova P2 control: a normal store and engine install",
          r.returncode == 0 and engine_files_protected(os.path.realpath(shared_link)), r.stdout + r.stderr)

    # (1) a 0777 directory at the engine's own name, holding exactly the engine's files 0644: it is
    # NOT reused; the release installs a fresh 0755 tree and the link never resolves to the 0777 one.
    bw, dw, _ = stage(tmp, "v0.4.0-rc.14-1-g7777777")
    mw = json.load(open(os.path.join(bw, "MANIFEST.json")))
    planted = os.path.join(builds, mw["engine_digest"])
    shutil.rmtree(planted, ignore_errors=True)
    shutil.copytree(os.path.join(bw, "shared.builds", mw["engine_digest"]), planted)
    for f in os.listdir(planted):
        os.chmod(os.path.join(planted, f), 0o644)
    os.chmod(planted, 0o777)
    r = install(bw, dw, "--apply")
    active = os.path.realpath(shared_link)
    check("Nova P2 (1): a writable engine directory with matching files is not reused",
          r.returncode == 0 and active != os.path.realpath(planted) and engine_files_protected(active),
          (r.stdout + r.stderr, active))
    shutil.rmtree(planted)
    live_hooks, live_shared = os.readlink(hooks), os.readlink(shared_link)
    live_bin = open(bin_path, "rb").read()

    def refused_nothing_changed(r):
        return (r.returncode == 1 and "nothing live was changed" in r.stderr
                and os.readlink(hooks) == live_hooks and os.readlink(shared_link) == live_shared
                and open(bin_path, "rb").read() == live_bin)

    # (2) a 0777 engine store (shared.builds): refused before anything live changes, and the
    # tree this run would have written is not left behind.
    bp, dp_, _ = stage(tmp, "v0.4.0-rc.15-1-g8888888")
    before = set(os.listdir(builds))
    os.chmod(builds, 0o777)
    r = install(bp, dp_, "--apply")
    os.chmod(builds, 0o755)
    check("Nova P2 (2): a writable engine store is refused, nothing live changed",
          refused_nothing_changed(r) and "writable by others" in r.stderr
          and set(os.listdir(builds)) == before, r.stdout + r.stderr)

    # (2b) a 0777 directory ABOVE the store, with the store itself 0755: refused the same way.
    os.chmod(os.path.join(dest, "opt/hestia"), 0o777)
    r = install(bp, dp_, "--apply")
    os.chmod(os.path.join(dest, "opt/hestia"), 0o755)
    check("Nova P2 (2b): a writable directory above the engine store is refused",
          refused_nothing_changed(r) and "writable by others" in r.stderr, r.stdout + r.stderr)

    # (3) the store redirected outside the configured client tree by a symlink: refused.
    outside = os.path.join(tmp, "outside-builds")
    os.rename(builds, outside)
    os.symlink(outside, builds)
    live_shared_real = os.path.realpath(shared_link)
    r = install(bp, dp_, "--apply")
    os.unlink(builds)
    os.rename(outside, builds)
    check("Nova P2 (3): an engine store redirected by a link is refused",
          r.returncode == 1 and "nothing live was changed" in r.stderr and "not a real directory" in r.stderr
          and os.readlink(hooks) == live_hooks, (r.stdout + r.stderr, live_shared_real))

    # (4) the stock layout-to-helper path: the operator's engine directory is 0777 at the engine's
    # own name, the layout copies it with `cp -a` (mode kept), and the FIRST release must not use it.
    import importlib.util as _ilu
    lspec = _ilu.spec_from_file_location("slt", os.path.join(HERE, "system_layout_test.py"))
    slt = _ilu.module_from_spec(lspec)
    lspec.loader.exec_module(slt)
    from pathlib import Path
    ltmp = os.path.join(tmp, "layout")
    os.makedirs(ltmp, mode=0o755)
    ldest = os.path.join(ltmp, "dest")
    lhome = Path(ltmp) / "op" / ".hestia"
    slt.make_old_home(lhome, Path(ldest) / "opt/hestia")
    b16, d16, _ = stage(tmp, "v0.4.0-rc.16-1-g9999999")
    m16 = json.load(open(os.path.join(b16, "MANIFEST.json")))
    op_engine = lhome / "shared.builds" / m16["engine_digest"]
    shutil.copytree(os.path.join(b16, "shared.builds", m16["engine_digest"]), op_engine)
    os.chmod(op_engine, 0o777)
    os.unlink(lhome / "shared")
    os.symlink(f"shared.builds/{m16['engine_digest']}", lhome / "shared")
    lay = subprocess.run(["bash", os.path.join(HERE, "hestia-system-layout.sh"), "--from", str(lhome),
                          "--operator", "op", "--destdir", ldest, "--apply"], capture_output=True, text=True)
    copied = os.path.join(ldest, "opt/hestia/shared.builds", m16["engine_digest"])
    lstore = os.path.join(ldest, "opt/hestia/shared.builds")
    check("Nova P2 (4) layout: the copied store and engine are not group- or world-writable (cp -a kept 0777)",
          lay.returncode == 0 and (os.stat(lstore).st_mode & 0o777) == 0o755
          and (os.stat(copied).st_mode & 0o022) == 0,
          lay.stdout[-800:] + lay.stderr[-800:])
    # The helper must not depend on that: loosen the copied engine again (an older layout, or a
    # change after it), and the first release must still not use it.
    os.chmod(copied, 0o777)
    with open(os.path.join(ldest, "opt/hestia/endpoint"), "w") as f:
        f.write(f"http://127.0.0.1:{srv.server_address[1]}/mcp\n")
    os.makedirs(os.path.join(ldest, "usr/local/bin"), mode=0o755, exist_ok=True)
    lbin = os.path.join(ldest, "usr/local/bin/hestia")
    lrestart = f"{lbin} --version | sed -e 's/.*(//' -e 's/).*//' > {state}"
    r = run(INSTALL, b16, "--expect", d16, "--destdir", ldest, "--restart-cmd", lrestart,
            "--ready-secs", "4", "--apply")
    lactive = os.path.realpath(os.path.join(ldest, "opt/hestia/shared"))
    check("Nova P2 (4): the first release after the stock layout installs a fresh engine, not the copied 0777 one",
          r.returncode == 0 and lactive != os.path.realpath(copied) and engine_files_protected(lactive),
          (r.stdout[-800:] + r.stderr[-800:], lactive))
    subprocess.run(["sh", "-c", restart_ok])

    # ---- Nova's review of #1788 at da1e3f6c: five findings, each reproduced here --------------------
    live_tree = os.readlink(hooks)
    live_build = json.load(open(os.path.join(dest, "opt/hestia/releases/installed.json")))["build"]
    live_bin = open(bin_path, "rb").read()

    # P1 manifest: the digest acted on and recorded is the one verified, even if MANIFEST.json is
    # replaced after verification.
    b8, d8, _ = stage(tmp, "v0.4.0-rc.8-1-g2222222")
    bundle8, m8, listed8 = hsi.verify_bundle(b8, d8, dest)
    with open(os.path.join(b8, "MANIFEST.json"), "a") as fh:
        fh.write("\n")
    hsi.apply(paths, bundle8, m8, listed8, restart_cmd, 4, dest)
    rec8 = json.load(open(os.path.join(dest, "opt/hestia/releases/installed.json")))
    check("Nova P1 manifest: the receipt carries the reviewed digest, not a later re-read",
          rec8["build"] == "v0.4.0-rc.8-1-g2222222" and rec8["manifest_sha256"] == d8, rec8)
    live_tree = os.readlink(hooks)
    live_bin = open(bin_path, "rb").read()

    # P1 same-build reinstall: a staging failure while reinstalling the LIVE build leaves its gate in
    # place and changes nothing.
    b9, d9, _ = stage(tmp, "v0.4.0-rc.8-1-g2222222-again")
    bundle9, m9, listed9 = hsi.verify_bundle(b9, d9, dest)
    m9 = dict(m9)
    m9["build"] = "v0.4.0-rc.8-1-g2222222"  # the same build as the live one
    real_install_tree = hsi.install_tree

    def failing_install_tree(bundle, prefix, listed, dest_dir, destdir):
        if prefix == "hooks":
            raise OSError("injected staging failure")
        return real_install_tree(bundle, prefix, listed, dest_dir, destdir)

    hsi.install_tree = failing_install_tree
    try:
        hsi.apply(paths, bundle9, m9, listed9, restart_cmd, 4, dest)
        out9 = "installed"
    except hsi.Failed as e:
        out9 = str(e)
    hsi.install_tree = real_install_tree
    check("Nova P1 same build: a staging failure reinstalling the live build keeps its gate",
          "nothing live was changed" in out9 and os.readlink(hooks) == live_tree
          and os.path.isfile(os.path.join(hooks, "claude-code", "pre_tool_use.py")), out9)

    # P2 short writes: a writer that accepts only 7 bytes per call still installs whole files.
    real_write = hsi.os.write
    hsi.os.write = lambda fd, data: real_write(fd, bytes(data[:7]))
    b10, d10, _ = stage(tmp, "v0.4.0-rc.10-1-g3333333")
    bundle10, m10, listed10 = hsi.verify_bundle(b10, d10, dest)
    try:
        hsi.apply(paths, bundle10, m10, listed10, restart_cmd, 4, dest)
        out10 = "installed"
    except hsi.Failed as e:
        out10 = str(e)
    hsi.os.write = real_write
    src_gate = open(os.path.join(b10, "hooks", "claude-code", "pre_tool_use.py"), "rb").read()
    dst_gate = open(os.path.join(hooks, "claude-code", "pre_tool_use.py"), "rb").read()
    check("Nova P2 short writes: short os.write calls still install the whole reviewed file",
          out10 == "installed" and src_gate == dst_gate, out10)
    live_tree = os.readlink(hooks)
    live_bin = open(bin_path, "rb").read()
    live_record = open(os.path.join(dest, "var/lib/hestia/current-build.json")).read()
    live_installed = open(os.path.join(dest, "opt/hestia/releases/installed.json")).read()

    # P2 release record: a failure writing installed.json rolls the whole release back.
    real_write_json = hsi.write_json

    def failing_write_json(path, doc, destdir, mode=0o644):
        if path.endswith("installed.json"):
            raise OSError("injected record failure")
        return real_write_json(path, doc, destdir, mode)

    hsi.write_json = failing_write_json
    b11, d11, _ = stage(tmp, "v0.4.0-rc.11-1-g4444444")
    bundle11, m11, listed11 = hsi.verify_bundle(b11, d11, dest)
    try:
        hsi.apply(paths, bundle11, m11, listed11, restart_cmd, 4, dest)
        out11 = "installed"
    except hsi.Failed as e:
        out11 = str(e)
    hsi.write_json = real_write_json
    check("Nova P2 record: a failure writing the release record rolls everything back",
          "injected record failure" in out11 and os.readlink(hooks) == live_tree
          and open(bin_path, "rb").read() == live_bin
          and open(os.path.join(dest, "var/lib/hestia/current-build.json")).read() == live_record
          and open(os.path.join(dest, "opt/hestia/releases/installed.json")).read() == live_installed, out11)

    # P2 rollback permissions: under umask 077 a rollback still restores the daemon record 0644.
    old_umask = os.umask(0o077)
    b12, d12, _ = stage(tmp, "v0.4.0-rc.12-1-g5555555")
    bundle12, m12, listed12 = hsi.verify_bundle(b12, d12, dest)
    try:
        hsi.apply(paths, bundle12, m12, listed12, ["sh", "-c", "echo broken > " + state], 4, dest)
        out12 = "installed"
    except hsi.Failed as e:
        out12 = str(e)
    os.umask(old_umask)
    subprocess.run(["sh", "-c", restart_ok])
    rec_mode = os.stat(os.path.join(dest, "var/lib/hestia/current-build.json")).st_mode & 0o777
    check("Nova P2 rollback mode: under umask 077 the restored daemon record is 0644",
          "did not answer" in out12 and rec_mode == 0o644, (out12, oct(rec_mode)))

    srv.shutdown()
    shutil.rmtree(tmp, ignore_errors=True)
    print(f"failures={failures}")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
