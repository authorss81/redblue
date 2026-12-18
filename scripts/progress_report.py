#!/usr/bin/env python3
"""Compact, human-readable Redblue ecosystem progress report (HTML + CLI summary)."""

from __future__ import annotations

import argparse
import html
import json
import os
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime
from pathlib import Path
from typing import Any


ROOT = Path(__file__).resolve().parent.parent
OUT_HTML = Path(tempfile.gettempdir()) / "redblue_progress_report.html"
OUT_JSON = Path(tempfile.gettempdir()) / "redblue_progress_latest.json"

REPOS = [
    "authorss81/redblue",
    "authorss81/rbops",
    "authorss81/rb-packages-ops",
    "authorss81/rb-apps-ops",
    "authorss81/rbos-ops",
    "rb-lean/rean-ops",
    "authorss81/rb-ide-ops",
]


def _fmt_secs(secs: int) -> str:
    h = secs // 3600
    m = (secs % 3600) // 60
    s = secs % 60
    if h:
        return f"{h}h{m:02d}m"
    if m:
        return f"{m}m{s:02d}s"
    return f"{s}s"


def _window_waste_breakdown(prev_iso: str | None, cur_iso: str | None) -> list[dict[str, Any]]:
    if not prev_iso or not cur_iso:
        return []
    t0 = datetime.fromisoformat(prev_iso.replace("Z", "+00:00"))
    t1 = datetime.fromisoformat(cur_iso.replace("Z", "+00:00"))

    def _scan_repo(repo: str) -> dict[str, Any] | None:
        p = subprocess.run(
            ["gh", "run", "list", "-R", repo, "--limit", "40",
             "--json", "databaseId,workflowName,status,conclusion,createdAt,updatedAt"],
            capture_output=True, text=True, timeout=30,
        )
        if p.returncode != 0 or not p.stdout.strip():
            return None
        wasted = 0
        succ = 0
        runs: list[dict[str, Any]] = []
        for x in json.loads(p.stdout):
            if x.get("status") != "completed":
                continue
            ua = x.get("updatedAt") or x.get("createdAt")
            if not ua:
                continue
            dt = datetime.fromisoformat(ua.replace("Z", "+00:00"))
            if not (t0 <= dt <= t1):
                continue
            c0 = datetime.fromisoformat(x["createdAt"].replace("Z", "+00:00"))
            secs = max(0, int((dt - c0).total_seconds()))
            if x.get("conclusion") == "success":
                succ += secs
            else:
                wasted += secs
                runs.append({
                    "id": x.get("databaseId"),
                    "workflow": x.get("workflowName"),
                    "conclusion": x.get("conclusion"),
                    "dur": _fmt_secs(secs),
                    "secs": secs,
                })
        if not wasted and not succ:
            return None
        runs.sort(key=lambda r: r["secs"], reverse=True)
        return {
            "repo": repo,
            "wasted": _fmt_secs(wasted),
            "wasted_secs": wasted,
            "success": _fmt_secs(succ),
            "runs": runs,
        }

    with ThreadPoolExecutor(max_workers=7) as ex:
        rows = [r for r in ex.map(_scan_repo, REPOS) if r and r["wasted_secs"] > 0]
    rows.sort(key=lambda r: r["wasted_secs"], reverse=True)
    return rows


def _badge(text: str, kind: str = "ok") -> str:
    colors = {
        "ok": ("#dcfce7", "#166534"),
        "warn": ("#fef9c3", "#854d0e"),
        "bad": ("#fee2e2", "#991b1b"),
        "info": ("#e0f2fe", "#075985"),
    }
    bg, fg = colors.get(kind, colors["info"])
    return f'<span class="badge" style="background:{bg};color:{fg}">{html.escape(str(text))}</span>'


def _render_html(d: dict[str, Any], waste_rows: list[dict[str, Any]]) -> str:
    delta = d.get("delta_since_last_run") or {}
    rc = d.get("regression_checks") or {}
    rot = d.get("workflow_rotation_quota_check") or {}
    etw = d.get("ecosystem_time_wasted") or {}
    live = d.get("live_activity") or {}

    rbops = d.get("rbops") or {}
    pkgs = d.get("rb_packages") or {}
    apps = d.get("rb_apps") or {}
    rbos = d.get("rbos") or {}
    rean = d.get("rean") or {}

    pkg_ph = pkgs.get("phases") or {}
    app_ph = apps.get("phases") or {}
    rbos_ph = rbos.get("phases") or {}
    rean_ph = rean.get("phases") or {}

    sh = delta.get("slices_hardened_this_window") or {}
    new_pkgs = delta.get("new_packages") or []
    new_apps = delta.get("new_apps") or []
    pkg_tr = delta.get("pkg_transition_details") or []
    app_tr = delta.get("app_transition_details") or []
    regs = rc.get("regressions_detected") or []

    rot_status = rot.get("status", "UNKNOWN")
    rot_badge = _badge(rot_status, "ok" if rot_status == "OK" else "bad")
    reg_badge = _badge(rc.get("regression_status", "UNKNOWN"), "ok" if not regs else "bad")

    def _tr_list(items: list[str], empty_msg: str = "None") -> str:
        if not items:
            return f'<span class="muted">{empty_msg}</span>'
        shown = items[:30]
        extra = f" (+{len(items) - 30} more)" if len(items) > 30 else ""
        return " ".join(f'<code>{html.escape(x)}</code>' for x in shown) + html.escape(extra)

    active_rows = []
    for track, lst in (("rb-packages", live.get("rb_packages") or []), ("rb-apps", live.get("rb_apps") or []), ("rbos", live.get("rbos") or [])):
        for it in lst:
            active_rows.append(
                f"<tr><td>{html.escape(track)}</td><td><code>{html.escape(str(it.get('id','')))}</code></td>"
                f"<td><b>{html.escape(str(it.get('target','')))}</b></td>"
                f"<td>{html.escape(str(it.get('type','')))} s{html.escape(str(it.get('slice','')))}</td>"
                f"<td>{html.escape(str(it.get('claimed_by','')))}</td>"
                f"<td>{html.escape(str(it.get('elapsed','')))}</td></tr>"
            )

    waste_html_rows = []
    for wr in waste_rows:
        detail = ", ".join(
            f"{html.escape(str(r['workflow']))} #{r['id']} ({html.escape(str(r['conclusion']))}, {r['dur']})"
            for r in wr["runs"][:6]
        )
        if len(wr["runs"]) > 6:
            detail += f" (+{len(wr['runs']) - 6} more)"
        waste_html_rows.append(
            f"<tr><td><b>{html.escape(wr['repo'])}</b></td><td>{wr['wasted']}</td>"
            f"<td>{wr['success']}</td><td>{len(wr['runs'])}</td><td class='small'>{detail}</td></tr>"
        )

    track_rows = [
        ("rbops (Core)", f"{rbops.get('done_count', 0)} done", f"blocked: {len(rbops.get('blocked') or [])}", "-", "-"),
        ("rb-packages", f"{pkgs.get('dir_count', 0)} dirs ({pkgs.get('v1_gate_10k_pct', 0)}% 10k)",
         json.dumps(pkg_ph.get("counts") or {}),
         f"{pkg_ph.get('slice_dist') or {}} | <3: {pkg_ph.get('under_3_slices_count', 0)}",
         f"rbl:{(pkgs.get('extension_counts') or {}).get('rbl',0)} rb:{(pkgs.get('extension_counts') or {}).get('rb',0)}"),
        ("rb-apps", f"{apps.get('dir_count', 0)} dirs",
         json.dumps(app_ph.get("counts") or {}),
         f"{app_ph.get('slice_dist') or {}} | <3: {app_ph.get('under_3_slices_count', 0)}",
         f"rbl:{(apps.get('extension_counts') or {}).get('rbl',0)} rb:{(apps.get('extension_counts') or {}).get('rb',0)}"),
        ("rbos", f"{rbos.get('file_count', 0)} files",
         json.dumps(rbos_ph.get("counts") or {}),
         f"{rbos_ph.get('slice_dist') or {}}",
         f"Makefile:{(rc.get('rbos_makefile') or {}).get('ok')} .gitignore:{(rc.get('rbos_gitignore') or {}).get('ok')}"),
        ("rean (Paused)", "-", json.dumps(rean_ph.get("counts") or {}), f"{rean_ph.get('slice_dist') or {}}", "-"),
    ]
    track_html = "".join(
        f"<tr><td><b>{html.escape(a)}</b></td><td>{html.escape(b)}</td><td class='small'>{html.escape(c)}</td>"
        f"<td class='small'>{html.escape(dd)}</td><td class='small'>{html.escape(e)}</td></tr>"
        for a, b, c, dd, e in track_rows
    )

    insp_rows = []
    for label, src in (("pkg", pkgs.get("random_inspect") or {}), ("app", apps.get("random_inspect") or {})):
        for name, info in src.items():
            insp_rows.append(
                f"<tr><td>{label}</td><td><b>{html.escape(name)}</b></td><td>{info.get('slices','-')}</td>"
                f"<td>{info.get('total_files','-')}</td><td>{info.get('test_files','-')}</td></tr>"
            )

    reg_list = "".join(f"<li>{html.escape(r)}</li>" for r in regs) or "<li class='muted'>None — all checks green.</li>"
    prs_issues = d.get("open_prs_and_issues") or {}
    pr_issue_html = (
        "".join(
            f"<li><b>{html.escape(r)}</b>: PRs={len(v.get('open_prs') or [])}, Issues={len(v.get('open_issues') or [])}</li>"
            for r, v in prs_issues.items()
        )
        or "<li class='muted'>None</li>"
    )

    return f"""<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Redblue Progress — {html.escape(str(d.get('generated_at','')))}</title>
<style>
body{{font-family:Segoe UI,system-ui,sans-serif;max-width:1180px;margin:24px auto;padding:0 16px;background:#f8fafc;color:#0f172a}}
h1{{margin:0 0 4px;font-size:22px}} .sub{{color:#475569;font-size:13px;margin-bottom:18px}}
.grid{{display:grid;grid-template-columns:repeat(auto-fit,minmax(200px,1fr));gap:12px;margin-bottom:18px}}
.card{{background:#fff;border:1px solid #e2e8f0;border-radius:10px;padding:12px 14px;box-shadow:0 1px 2px rgba(0,0,0,.03)}}
.kpi{{font-size:22px;font-weight:700;margin-top:4px}} .lbl{{font-size:12px;color:#64748b;text-transform:uppercase;letter-spacing:.03em}}
.badge{{display:inline-block;padding:2px 8px;border-radius:999px;font-size:12px;font-weight:600}}
table{{width:100%;border-collapse:collapse;background:#fff;border:1px solid #e2e8f0;border-radius:8px;overflow:hidden;margin-bottom:16px}}
th,td{{text-align:left;padding:8px 10px;border-bottom:1px solid #f1f5f9;font-size:13px;vertical-align:top}}
th{{background:#f1f5f9;font-weight:600;color:#334155}} .small{{font-size:12px;color:#334155}} .muted{{color:#64748b}}
code{{background:#f1f5f9;padding:1px 5px;border-radius:4px;font-size:12px}} h2{{font-size:16px;margin:18px 0 8px}}
</style></head><body>
<h1>Redblue Ecosystem Progress</h1>
<div class="sub">Generated: {html.escape(str(d.get('generated_at','')))} &nbsp;|&nbsp; Window: {html.escape(str(delta.get('time_window','first run')))} &nbsp;|&nbsp; Status: {reg_badge} &nbsp;|&nbsp; Quota/No-Key: {rot_badge}</div>

<div class="grid">
  <div class="card"><div class="lbl">Packages Created</div><div class="kpi">+{len(new_pkgs)}</div><div class="small">{delta.get('new_packages_per_hour', 0)}/hr (Total: {pkgs.get('dir_count', 0)})</div></div>
  <div class="card"><div class="lbl">Slices Hardened</div><div class="kpi">+{sh.get('total', 0)}</div><div class="small">pkg +{sh.get('pkg', 0)}, app +{sh.get('app', 0)} ({delta.get('slices_hardened_per_hour', 0)}/hr)</div></div>
  <div class="card"><div class="lbl">Apps Created</div><div class="kpi">+{len(new_apps)}</div><div class="small">Total: {apps.get('dir_count', 0)} apps | rbops: {rbops.get('done_count', 0)}</div></div>
  <div class="card"><div class="lbl">Window Time Wasted</div><div class="kpi">{html.escape(str(delta.get('wasted_time_this_window', '0s')))}</div><div class="small">{delta.get('waste_pct_this_window', 0)}% waste (All-time: {html.escape(str(etw.get('total_wasted_time','-')))})</div></div>
</div>

<h2>Changes in This Window</h2>
<table>
  <tr><th>New Packages ({len(new_pkgs)})</th><td>{_tr_list(new_pkgs)}</td></tr>
  <tr><th>New Apps ({len(new_apps)})</th><td>{_tr_list(new_apps)}</td></tr>
  <tr><th>Package Slice Transitions</th><td>{_tr_list(pkg_tr)}</td></tr>
  <tr><th>App Slice Transitions</th><td>{_tr_list(app_tr)}</td></tr>
</table>

<h2>What Wasted Time in This Window</h2>
<table>
  <tr><th>Repo</th><th>Wasted</th><th>Success</th><th>Bad Runs</th><th>Runs (Workflow, Conclusion, Duration)</th></tr>
  {''.join(waste_html_rows) or '<tr><td colspan="5" class="muted">0s wasted in this window.</td></tr>'}
</table>

<h2>Active In-Progress Work ({len(active_rows)})</h2>
<table>
  <tr><th>Track</th><th>Phase</th><th>Target</th><th>Type</th><th>Worker</th><th>Elapsed</th></tr>
  {''.join(active_rows) or '<tr><td colspan="6" class="muted">No active claimed phases right now.</td></tr>'}
</table>

<h2>Track Totals, Slice Depth &amp; Extensions</h2>
<table>
  <tr><th>Track</th><th>Artifacts</th><th>Phase Counts</th><th>Slice Distribution</th><th>Extensions / Checks</th></tr>
  {track_html}
</table>

<h2>Health, Quota &amp; Open Items</h2>
<div class="card" style="margin-bottom:16px">
  <b>No-Key / Quota Check:</b> no_key_mode={rot.get('no_key_mode')}, max_retry={rot.get('max_retry_wait_secs')}s, terminate_ok={rot.get('workflow_terminate_ok')}, quota_loaded={rot.get('quota_loaded_runs')}/{rot.get('runs_scanned')}<br>
  <b>Similar pairs:</b> {html.escape(json.dumps(pkgs.get('similar_package_pairs') or []))} &nbsp;|&nbsp;
  <b>Unindexed pkgs:</b> {len(pkgs.get('unindexed_packages') or [])} &nbsp;|&nbsp;
  <b>Org reinstated:</b> {(d.get('org_reinstatement') or {}).get('restored')}
  <ul style="margin:8px 0 4px">{reg_list}</ul>
  <b>Open PRs &amp; Issues:</b><ul style="margin:4px 0 0">{pr_issue_html}</ul>
</div>

<h2>Random Package &amp; App Spot-Checks</h2>
<table>
  <tr><th>Kind</th><th>Name</th><th>Slices</th><th>Total Files</th><th>Test Files</th></tr>
  {''.join(insp_rows) or '<tr><td colspan="5" class="muted">No spot-check samples.</td></tr>'}
</table>
</body></html>"""


def main() -> int:
    ap = argparse.ArgumentParser(description="Generate and optionally open compact ecosystem progress report.")
    ap.add_argument("--no-save", action="store_true", help="Pass --no-save to ecosystem_progress.py")
    ap.add_argument("--open", action="store_true", help="Open the HTML report in the default browser")
    args = ap.parse_args()

    cmd = [sys.executable, str(ROOT / "scripts" / "ecosystem_progress.py")]
    if args.no_save:
        cmd.append("--no-save")
    proc = subprocess.run(cmd, cwd=str(ROOT), capture_output=True, text=True)
    if proc.returncode != 0 or not proc.stdout.strip():
        sys.stderr.write(proc.stderr or "ecosystem_progress.py failed\n")
        return proc.returncode or 1

    data = json.loads(proc.stdout)
    OUT_JSON.write_text(json.dumps(data, indent=2), encoding="utf-8")
    delta = data.get("delta_since_last_run") or {}
    waste_rows = _window_waste_breakdown(delta.get("prev_timestamp"), delta.get("cur_timestamp"))
    OUT_HTML.write_text(_render_html(data, waste_rows), encoding="utf-8")

    sh = delta.get("slices_hardened_this_window") or {}
    print(
        f"Window: {delta.get('time_window', 'first run')}\n"
        f"  Packages created: +{len(delta.get('new_packages') or [])} ({delta.get('new_packages_per_hour', 0)}/hr)\n"
        f"  Slices hardened:  +{sh.get('total', 0)} (pkg +{sh.get('pkg', 0)}, app +{sh.get('app', 0)}; {delta.get('slices_hardened_per_hour', 0)}/hr)\n"
        f"  Apps created:     +{len(delta.get('new_apps') or [])}\n"
        f"  Window waste:     {delta.get('wasted_time_this_window', '0s')} ({delta.get('waste_pct_this_window', 0)}%)\n"
        f"  HTML report:      {OUT_HTML}\n"
        f"  JSON report:      {OUT_JSON}"
    )
    if waste_rows:
        print("  Waste breakdown:")
        for wr in waste_rows:
            print(f"    - {wr['repo']}: {wr['wasted']} across {len(wr['runs'])} run(s)")

    if args.open:
        if os.name == "nt":
            os.startfile(str(OUT_HTML))  # type: ignore[attr-defined]
        else:
            subprocess.Popen(["xdg-open", str(OUT_HTML)])
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
