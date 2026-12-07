#!/usr/bin/env python3
"""Fast parallel ecosystem progress, slice-depth, and workflow health auditor."""

from __future__ import annotations

import base64
import json
import random
import subprocess
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime
from typing import Any


def _gh_json(path: str) -> Any:
    p = subprocess.run(["gh", "api", path], capture_output=True, text=True)
    if p.returncode != 0 or not p.stdout.strip():
        return None
    try:
        return json.loads(p.stdout)
    except Exception:
        return None


def _duration_s(created: str | None, updated: str | None) -> str:
    if not created or not updated:
        return "-"
    try:
        t0 = datetime.fromisoformat(created.replace("Z", "+00:00"))
        t1 = datetime.fromisoformat(updated.replace("Z", "+00:00"))
        secs = max(0, int((t1 - t0).total_seconds()))
        return f"{secs // 60}m{secs % 60:02d}s" if secs >= 60 else f"{secs}s"
    except Exception:
        return "-"


def _workflow_runs_summary(repo: str, limit: int = 20) -> dict[str, list[dict[str, Any]]]:
    """Group recent runs by workflowName so queued/parallel runs never mask failures or active jobs."""
    p = subprocess.run(
        [
            "gh",
            "run",
            "list",
            "-R",
            repo,
            "--limit",
            str(limit),
            "--json",
            "databaseId,workflowName,status,conclusion,createdAt,updatedAt,headBranch,event",
        ],
        capture_output=True,
        text=True,
    )
    if p.returncode != 0 or not p.stdout.strip():
        return {}
    runs = json.loads(p.stdout)
    grouped: dict[str, list[dict[str, Any]]] = {}
    for r in runs:
        wf = r.get("workflowName") or "unknown"
        lst = grouped.setdefault(wf, [])
        if len(lst) < 3:
            lst.append(
                {
                    "id": r.get("databaseId"),
                    "status": r.get("status"),
                    "conclusion": r.get("conclusion") or "",
                    "branch": r.get("headBranch"),
                    "event": r.get("event"),
                    "dur": _duration_s(r.get("createdAt"), r.get("updatedAt")),
                    "at": r.get("createdAt"),
                }
            )
    return grouped


def _phases_detail(repo: str, item_key: str | None) -> dict[str, Any] | None:
    obj = _gh_json(f"repos/{repo}/contents/phases.json")
    if not obj or "content" not in obj:
        return None
    data = json.loads(base64.b64decode(obj["content"]).decode("utf-8"))
    ph = data.get("phases", [])
    counts = dict(Counter(x.get("status") for x in ph))
    other = [
        {k: x.get(k) for k in ("id", "package", "app", "component", "status", "attempts") if x.get(k) is not None}
        for x in ph
        if x.get("status") not in ("completed", "pending")
    ]
    res: dict[str, Any] = {
        "total": len(ph),
        "counts": counts,
        "harden_cursor": data.get("harden_cursor"),
        "other": other,
    }
    if item_key:
        slices = Counter(x.get(item_key) for x in ph if x.get(item_key) and x.get("status") == "completed")
        res["unique_completed"] = len(slices)
        res["under_3_slices"] = sorted([k for k, v in slices.items() if v < 3])
        res["under_10_slices_count"] = sum(1 for v in slices.values() if v < 10)
        res["slice_dist"] = dict(Counter(slices.values()))
        res["max_slice"] = max(slices.values()) if slices else 0
    return res


def _tree_paths(repo: str) -> list[str]:
    t = _gh_json(f"repos/{repo}/git/trees/HEAD?recursive=1")
    return [x["path"] for x in t["tree"] if x["type"] == "blob"] if t and "tree" in t else []


def _sample_packages(pkg_names: list[str], count: int = 3) -> dict[str, Any]:
    picks = random.sample(pkg_names, min(count, len(pkg_names))) if pkg_names else []
    out: dict[str, Any] = {}
    for name in picks:
        s = _gh_json(f"repos/authorss81/rb-packages/contents/packages/{name}/src/{name}.rb")
        t = _gh_json(f"repos/authorss81/rb-packages/contents/packages/{name}/tests/{name}_test.rb")
        st = base64.b64decode(s["content"]).decode("utf-8", errors="ignore") if s and "content" in s else ""
        tt = base64.b64decode(t["content"]).decode("utf-8", errors="ignore") if t and "content" in t else ""
        out[name] = {
            "src_lines": len(st.splitlines()),
            "test_lines": len(tt.splitlines()),
            "test_cases": sum(1 for ln in tt.splitlines() if ln.strip().startswith("test ")),
            "edge_checks": sum(
                1
                for ln in tt.lower().splitlines()
                if any(w in ln for w in ("empty", "invalid", "error", "malformed", "overflow", "zero", "negative", "nil", "boundary"))
            ),
        }
    return out


def _check_org_restored() -> dict[str, Any]:
    p = subprocess.run(["gh", "workflow", "run", "smoke_test.yml", "-R", "rb-pkg-math/ops"], capture_output=True, text=True)
    return {"restored": p.returncode == 0, "rc": p.returncode, "err": p.stderr.strip()[:140]}


def main() -> int:
    with ThreadPoolExecutor(max_workers=14) as ex:
        f_pkgs_t = ex.submit(_tree_paths, "authorss81/rb-packages")
        f_pkgs_ph = ex.submit(_phases_detail, "authorss81/rb-packages-ops", "package")
        f_pkgs_r = ex.submit(_workflow_runs_summary, "authorss81/rb-packages-ops", 20)
        f_rbpkg_t = ex.submit(_tree_paths, "authorss81/rb-pkg")

        f_apps_t = ex.submit(_tree_paths, "authorss81/rb-apps")
        f_apps_ph = ex.submit(_phases_detail, "authorss81/rb-apps-ops", "app")
        f_apps_r = ex.submit(_workflow_runs_summary, "authorss81/rb-apps-ops", 20)

        f_rbos_t = ex.submit(_tree_paths, "authorss81/rbos")
        f_rbos_ph = ex.submit(_phases_detail, "authorss81/rbos-ops", "component")
        f_rbos_r = ex.submit(_workflow_runs_summary, "authorss81/rbos-ops", 20)

        f_rean_t = ex.submit(_tree_paths, "rb-lean/rean")
        f_rean_ph = ex.submit(_phases_detail, "rb-lean/rean-ops", "component")
        f_rean_r = ex.submit(_workflow_runs_summary, "rb-lean/rean-ops", 20)

        f_rbops_t = ex.submit(_tree_paths, "authorss81/rbops")
        f_rbops_r = ex.submit(_workflow_runs_summary, "authorss81/rbops", 20)
        f_rb_r = ex.submit(_workflow_runs_summary, "authorss81/redblue", 20)
        f_org = ex.submit(_check_org_restored)

    pkg_paths = f_pkgs_t.result()
    pkgs = sorted({p.split("/")[1] for p in pkg_paths if p.startswith("packages/") and not p.endswith(".gitkeep")})
    apps = sorted({p.split("/")[1] for p in f_apps_t.result() if p.startswith("apps/") and not p.endswith(".gitkeep")})
    rbpkg_f = f_rbpkg_t.result()
    rbos_f = [p for p in f_rbos_t.result() if (p.startswith("sim/") or p.startswith("kernel/") or p.startswith("modules/")) and not p.endswith(".gitkeep")]
    rean_lean = sorted([p for p in f_rean_t.result() if p.startswith("lean/") and p.endswith(".lean")])
    rbops_p = f_rbops_t.result()
    rbops_done = sorted([p for p in rbops_p if p.startswith("phases/phase-") and p.endswith("/.done")])
    rbops_blk = sorted([p for p in rbops_p if p.startswith("phases/phase-") and p.endswith("/.blocked")])

    report = {
        "org_reinstatement": f_org.result(),
        "redblue": {"workflows": f_rb_r.result()},
        "rbops": {
            "done_count": len(rbops_done),
            "last_done": rbops_done[-5:],
            "blocked": rbops_blk,
            "workflows": f_rbops_r.result(),
        },
        "rb_packages": {
            "dir_count": len(pkgs),
            "all_packages": pkgs,
            "rb_pkg_indexed": sum(1 for p in rbpkg_f if p.startswith("index/") and p.endswith(".json")),
            "active_leases": sorted([p for p in rbpkg_f if p.startswith("leases/") and p.endswith(".json")]),
            "phases": f_pkgs_ph.result(),
            "workflows": f_pkgs_r.result(),
            "random_inspect": _sample_packages(pkgs, 3),
        },
        "rb_apps": {
            "dir_count": len(apps),
            "all_apps": apps,
            "phases": f_apps_ph.result(),
            "workflows": f_apps_r.result(),
        },
        "rbos": {
            "file_count": len(rbos_f),
            "phases": f_rbos_ph.result(),
            "workflows": f_rbos_r.result(),
        },
        "rean": {
            "lean_proofs": rean_lean,
            "phases": f_rean_ph.result(),
            "workflows": f_rean_r.result(),
        },
    }
    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
