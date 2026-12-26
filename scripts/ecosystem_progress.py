#!/usr/bin/env python3
"""Fast parallel ecosystem progress, slice-depth, time-wasted, and delta auditor."""

from __future__ import annotations

import argparse
import base64
import json
import os
import random
import re
import subprocess
import tempfile
import zipfile
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any


SNAPSHOT_PATH = Path(tempfile.gettempdir()) / "redblue_ecosystem_progress_snapshot.json"


def _gh_json(path: str) -> Any:
    p = subprocess.run(["gh", "api", path], capture_output=True, text=True)
    if p.returncode != 0 or not p.stdout.strip():
        return None
    try:
        return json.loads(p.stdout)
    except Exception:
        return None


def _parse_iso(ts: str | None) -> datetime | None:
    if not ts:
        return None
    try:
        return datetime.fromisoformat(ts.replace("Z", "+00:00"))
    except Exception:
        return None


def _fmt_secs(secs: int) -> str:
    if secs < 60:
        return f"{secs}s"
    if secs < 3600:
        return f"{secs // 60}m{secs % 60:02d}s"
    hrs = secs // 3600
    mins = (secs % 3600) // 60
    return f"{hrs}h{mins:02d}m"


def _duration_secs(created: str | None, updated: str | None) -> int:
    t0, t1 = _parse_iso(created), _parse_iso(updated)
    if not t0 or not t1:
        return 0
    return max(0, int((t1 - t0).total_seconds()))


def _workflow_runs_summary(repo: str, limit: int = 100) -> dict[str, Any]:
    """Group recent runs by workflowName and compute exact wasted runner time."""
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
        return {"grouped": {}, "waste": {}}
    runs = json.loads(p.stdout)
    grouped: dict[str, list[dict[str, Any]]] = {}
    waste_by_concl: Counter[str] = Counter()
    count_by_concl: Counter[str] = Counter()
    success_secs = 0
    success_runs = 0
    active_runs = 0
    finished_runs: list[dict[str, Any]] = []
    last_10_runs: list[dict[str, Any]] = []

    for r in runs:
        wf = r.get("workflowName") or "unknown"
        secs = _duration_secs(r.get("createdAt"), r.get("updatedAt"))
        status = r.get("status") or ""
        concl = r.get("conclusion") or ""
        if status in ("in_progress", "queued", "pending", "waiting"):
            active_runs += 1
        elif concl == "success":
            success_runs += 1
            success_secs += secs
            finished_runs.append({"at": r.get("updatedAt") or r.get("createdAt"), "secs": secs, "conclusion": concl})
        elif concl in ("failure", "cancelled", "timed_out", "startup_failure", "action_required"):
            count_by_concl[concl] += 1
            waste_by_concl[concl] += secs
            finished_runs.append({"at": r.get("updatedAt") or r.get("createdAt"), "secs": secs, "conclusion": concl})

        if status == "completed" and not (concl == "cancelled" and secs < 120) and len(last_10_runs) < 10:
            last_10_runs.append(
                {
                    "id": r.get("databaseId"),
                    "workflow": wf,
                    "conclusion": concl,
                    "dur": _fmt_secs(secs),
                    "secs": secs,
                    "at": r.get("createdAt"),
                    "ended_at": r.get("updatedAt"),
                }
            )

        lst = grouped.setdefault(wf, [])
        if len(lst) < 3:
            lst.append(
                {
                    "id": r.get("databaseId"),
                    "status": status,
                    "conclusion": concl,
                    "branch": r.get("headBranch"),
                    "event": r.get("event"),
                    "dur": _fmt_secs(secs) if secs or status == "completed" else "-",
                    "at": r.get("createdAt"),
                }
            )

    wasted_secs = sum(waste_by_concl.values())
    total_finished_secs = wasted_secs + success_secs
    waste = {
        "runs_inspected": len(runs),
        "active_runs": active_runs,
        "success_runs": success_runs,
        "success_time": _fmt_secs(success_secs),
        "failed_runs": count_by_concl.get("failure", 0),
        "failed_time": _fmt_secs(waste_by_concl.get("failure", 0)),
        "cancelled_runs": count_by_concl.get("cancelled", 0),
        "cancelled_time": _fmt_secs(waste_by_concl.get("cancelled", 0)),
        "timed_out_runs": count_by_concl.get("timed_out", 0),
        "wasted_secs": wasted_secs,
        "wasted_time": _fmt_secs(wasted_secs),
        "success_secs": success_secs,
        "waste_pct": round((wasted_secs * 100.0) / total_finished_secs, 1) if total_finished_secs else 0.0,
    }
    return {"grouped": grouped, "waste": waste, "finished_runs": finished_runs, "last_10_runs": last_10_runs}


def _failure_diagnostics(repo: str, grouped: dict[str, list[dict[str, Any]]]) -> list[dict[str, Any]]:
    """Fetch failed jobs, steps, and key error lines for the latest failed run of each failing workflow."""
    targets: list[tuple[str, dict[str, Any]]] = []
    for wf, lst in grouped.items():
        latest_fail = next((r for r in lst if r.get("conclusion") in ("failure", "timed_out", "startup_failure")), None)
        latest_done = next((r for r in lst if r.get("status") == "completed"), None)
        # Inspect if the latest completed run failed, or if any recent run in last 3 failed
        pick = latest_done if (latest_done and latest_done.get("conclusion") in ("failure", "timed_out", "startup_failure")) else latest_fail
        if pick and pick.get("id"):
            targets.append((wf, pick))

    def _inspect_one(item: tuple[str, dict[str, Any]]) -> dict[str, Any]:
        wf, run = item
        rid = str(run["id"])
        pj = subprocess.run(["gh", "run", "view", rid, "-R", repo, "--json", "jobs"], capture_output=True, text=True)
        failed_jobs: list[dict[str, Any]] = []
        if pj.returncode == 0 and pj.stdout.strip():
            try:
                for j in json.loads(pj.stdout).get("jobs", []):
                    if j.get("conclusion") in ("failure", "timed_out", "startup_failure"):
                        steps = [s.get("name") for s in j.get("steps", []) if s.get("conclusion") == "failure"]
                        failed_jobs.append({"job": j.get("name"), "failed_steps": steps})
            except Exception:
                pass
        pl = subprocess.run(["gh", "run", "view", rid, "-R", repo, "--log-failed"], capture_output=True, text=True)
        err_lines: list[str] = []
        if pl.returncode == 0 and pl.stdout:
            needles = ("panicked at", "error: test failed", "test result: FAILED", "::error::", "AssertionError", "Traceback", "FAIL", "error[", "exit code", "HTTP 4", "HTTP 5", "CONFLICT", "Merge conflict", "cannot lock ref", "failed to push", "timed out", "needs_human")
            for ln in pl.stdout.splitlines():
                if any(k in ln for k in needles):
                    clean = ln.strip()
                    if len(clean) > 220:
                        clean = clean[:220] + "..."
                    if clean not in err_lines:
                        err_lines.append(clean)
                    if len(err_lines) >= 10:
                        break
        has_conflict = any(k in ln for ln in err_lines for k in ("CONFLICT", "Merge conflict", "cannot lock ref", "failed to push"))
        return {
            "repo": repo,
            "workflow": wf,
            "run_id": run.get("id"),
            "branch": run.get("branch"),
            "at": run.get("at"),
            "is_latest_completed": any(
                r.get("id") == run.get("id")
                for r in grouped.get(wf, [])[:1]
            ) or (next((r.get("id") for r in grouped.get(wf, []) if r.get("status") == "completed"), None) == run.get("id")),
            "failed_jobs": failed_jobs,
            "has_merge_or_push_conflict": has_conflict,
            "error_excerpt": err_lines,
        }

    if not targets:
        return []
    with ThreadPoolExecutor(max_workers=min(6, len(targets))) as ex:
        return list(ex.map(_inspect_one, targets))


def _phases_detail(repo: str, item_key: str | None) -> dict[str, Any] | None:
    obj = _gh_json(f"repos/{repo}/contents/phases.json")
    if not obj:
        return None
    raw_b64 = obj.get("content") or ""
    if not raw_b64.strip() and obj.get("sha"):
        blob = _gh_json(f"repos/{repo}/git/blobs/{obj['sha']}")
        raw_b64 = (blob or {}).get("content") or ""
    if not raw_b64.strip():
        return None
    data = json.loads(base64.b64decode(raw_b64).decode("utf-8"))
    ph = data.get("phases", [])
    counts = dict(Counter(x.get("status") for x in ph))
    other = [
        {k: x.get(k) for k in ("id", "package", "app", "component", "status", "attempts", "claimed_by", "claimed_at") if x.get(k) is not None}
        for x in ph
        if x.get("status") not in ("completed", "pending")
    ]

    now = datetime.now(timezone.utc)
    recent_24h = 0
    recent_1h = 0
    for x in ph:
        if x.get("status") == "completed":
            ts = _parse_iso(x.get("completed_at") or x.get("updated_at"))
            if ts:
                age = (now - ts).total_seconds()
                if age <= 86400:
                    recent_24h += 1
                if age <= 3600:
                    recent_1h += 1

    active_work = []
    for x in ph:
        if x.get("status") == "in_progress":
            claimed_at = x.get("claimed_at")
            elapsed_s = _duration_secs(claimed_at, now.strftime("%Y-%m-%dT%H:%M:%SZ")) if claimed_at else 0
            active_work.append({
                "id": x.get("id"),
                "target": x.get("package") or x.get("app") or x.get("component"),
                "type": "hardening" if x.get("is_hardening") else "new",
                "slice": x.get("slice", 1),
                "claimed_by": x.get("claimed_by"),
                "claimed_at": claimed_at,
                "elapsed": _fmt_secs(elapsed_s) if elapsed_s else "-",
            })

    def _target_of(x: dict) -> str:
        return str(x.get("package") or x.get("app") or x.get("component") or x.get("id") or "")

    inflight_targets: dict[str, list[dict]] = {}
    for x in ph:
        if x.get("status") == "in_progress":
            inflight_targets.setdefault(_target_of(x), []).append(x)
    duplicate_target_concurrency = [
        {
            "target": t,
            "count": len(v),
            "claimed_by": sorted({str(p.get("claimed_by") or "?") for p in v}),
            "phases": sorted(str(p.get("id")) for p in v),
        }
        for t, v in sorted(inflight_targets.items())
        if len(v) > 1
    ]

    # Only true duplicates count: the same target AND the same slice. A target
    # legitimately holds slice N and slice N+1 pending at once (that is the
    # hardening pipeline working as designed), and flagging that hid the real
    # defect - two identical phases for one app that made two workers edit the
    # same tree and collide on push.
    pending_targets: dict[tuple[str, Any, bool], list[dict]] = {}
    for x in ph:
        if x.get("status") == "pending":
            pending_targets.setdefault(
                (_target_of(x), x.get("slice"), bool(x.get("is_hardening"))), []
            ).append(x)
    duplicate_pending_targets = [
        {
            "target": t,
            "slice": s,
            "hardening": h,
            "count": len(v),
            "phases": sorted(str(p.get("id")) for p in v),
        }
        for (t, s, h), v in sorted(pending_targets.items(), key=lambda kv: str(kv[0]))
        if len(v) > 1
    ]

    delivered_targets = {_target_of(x) for x in ph if x.get("status") == "completed"}
    pending_phases = [x for x in ph if x.get("status") == "pending"]
    pending_new = [x for x in pending_phases if not x.get("is_hardening")]
    pending_hardening = [x for x in pending_phases if x.get("is_hardening")]
    pending_rework = [x for x in pending_phases if _target_of(x) in delivered_targets]

    hardening_done = sum(1 for x in ph if x.get("status") == "completed" and x.get("is_hardening"))
    new_done = sum(1 for x in ph if x.get("status") == "completed" and not x.get("is_hardening"))

    res: dict[str, Any] = {
        "total": len(ph),
        "counts": counts,
        "hardening_completed": hardening_done,
        "new_completed": new_done,
        "completed_last_1h": recent_1h,
        "completed_last_24h": recent_24h,
        "harden_cursor": data.get("harden_cursor"),
        "active_work": active_work,
        "other": other,
        "pending_new": len(pending_new),
        "pending_hardening": len(pending_hardening),
        "pending_rework": len(pending_rework),
        "duplicate_target_concurrency": duplicate_target_concurrency,
        "duplicate_pending_targets": duplicate_pending_targets,
    }
    if item_key:
        slices = Counter(x.get(item_key) for x in ph if x.get(item_key) and x.get("status") == "completed")
        res["unique_completed"] = len(slices)
        res["total_completed_slices"] = sum(slices.values())
        res["slices_3plus_count"] = sum(1 for v in slices.values() if v >= 3)
        res["slices_10plus_count"] = sum(1 for v in slices.values() if v >= 10)
        res["under_3_slices_count"] = sum(1 for v in slices.values() if v < 3)
        under3 = sorted([k for k, v in slices.items() if v < 3])
        res["under_3_slices"] = under3 if len(under3) < 200 else under3[:50]
        res["under_10_slices_count"] = sum(1 for v in slices.values() if v < 10)
        res["slice_dist"] = dict(Counter(slices.values()))
        res["max_slice"] = max(slices.values()) if slices else 0
        res["_slice_map"] = dict(slices)
    return res


def _tree_blobs(repo: str) -> list[dict[str, Any]]:
    t = _gh_json(f"repos/{repo}/git/trees/HEAD?recursive=1")
    return [x for x in t["tree"] if x.get("type") == "blob"] if t and "tree" in t else []


def _tree_paths(repo: str) -> list[str]:
    return [x["path"] for x in _tree_blobs(repo)]


def _check_rbos_makefile() -> dict[str, Any]:
    obj = _gh_json("repos/authorss81/rbos/contents/Makefile")
    if not obj or "content" not in obj:
        return {"ok": False, "reason": "Makefile missing", "lines": 0}
    txt = base64.b64decode(obj["content"]).decode("utf-8", errors="ignore")
    lines = len(txt.splitlines())
    has_iso = any(ln.startswith("iso:") for ln in txt.splitlines())
    has_sim = any(ln.startswith("sim-test:") for ln in txt.splitlines())
    ok = lines >= 50 and has_iso and has_sim and "Tier 2 bare-metal ISO build not yet populated" not in txt
    return {"ok": ok, "lines": lines, "has_iso": has_iso, "has_sim_test": has_sim}


def _check_rbos_gitignore() -> dict[str, Any]:
    obj = _gh_json("repos/authorss81/rbos/contents/.gitignore")
    if not obj or "content" not in obj:
        return {"ok": False, "missing": ["/.gitignore"]}
    lines = {ln.strip() for ln in base64.b64decode(obj["content"]).decode("utf-8", errors="ignore").splitlines()}
    req = ["/build/", "*.o", "*.d", "*.elf", "*.so", "*.img"]
    missing = [r for r in req if r not in lines]
    return {"ok": not missing, "missing": missing}


def _open_prs_count(repo: str) -> int:
    prs = _gh_json(f"repos/{repo}/pulls?state=open&per_page=100")
    return len(prs) if isinstance(prs, list) else 0


def _commits_24h(repo: str) -> int:
    since = (datetime.now(timezone.utc) - timedelta(hours=24)).strftime("%Y-%m-%dT%H:%M:%SZ")
    commits = _gh_json(f"repos/{repo}/commits?since={since}&per_page=100")
    return len(commits) if isinstance(commits, list) else 0


def _sample_packages(pkg_names: list[str], slice_map: dict[str, int], count: int = 3) -> dict[str, Any]:
    picks = random.sample(pkg_names, min(count, len(pkg_names))) if pkg_names else []
    out: dict[str, Any] = {}
    for name in picks:
        s = (
            _gh_json(f"repos/authorss81/rb-packages/contents/packages/{name}/src/{name}.rbl")
            or _gh_json(f"repos/authorss81/rb-packages/contents/packages/{name}/src/{name}.redblue")
            or _gh_json(f"repos/authorss81/rb-packages/contents/packages/{name}/src/{name}.rb")
        )
        t = (
            _gh_json(f"repos/authorss81/rb-packages/contents/packages/{name}/tests/{name}_test.rbl")
            or _gh_json(f"repos/authorss81/rb-packages/contents/packages/{name}/tests/{name}_test.redblue")
            or _gh_json(f"repos/authorss81/rb-packages/contents/packages/{name}/tests/{name}_test.rb")
        )
        st = base64.b64decode(s["content"]).decode("utf-8", errors="ignore") if s and "content" in s else ""
        tt = base64.b64decode(t["content"]).decode("utf-8", errors="ignore") if t and "content" in t else ""
        out[name] = {
            "slices": slice_map.get(name, 0),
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


def _sample_apps(app_names: list[str], app_paths: list[str], slice_map: dict[str, int], count: int = 2) -> dict[str, Any]:
    picks = random.sample(app_names, min(count, len(app_names))) if app_names else []
    out: dict[str, Any] = {}
    for name in picks:
        prefix = f"apps/{name}/"
        files = [p for p in app_paths if p.startswith(prefix)]
        rb_files = [p for p in files if p.endswith((".rbl", ".redblue", ".rb"))]
        test_files = [p for p in rb_files if "test" in p.lower()]
        out[name] = {
            "slices": slice_map.get(name, 0),
            "total_files": len(files),
            "rb_files": len(rb_files),
            "test_files": len(test_files),
        }
    return out


def _worker_phase_timings(repo: str, grouped: dict[str, list[dict[str, Any]]]) -> dict[str, Any]:
    """Extract per-phase dispatch durations from the latest worker runs."""
    runs = grouped.get("Autonomous Pipeline Worker", [])[:3]
    secs_list: list[int] = []
    samples: list[dict[str, Any]] = []
    for r in runs:
        rid = r.get("id")
        if not rid:
            continue
        p = subprocess.run(["gh", "run", "view", str(rid), "-R", repo, "--json", "jobs"], capture_output=True, text=True)
        if p.returncode != 0 or not p.stdout.strip():
            continue
        try:
            jobs = json.loads(p.stdout).get("jobs", [])
        except Exception:
            continue
        for j in jobs:
            for s in j.get("steps", []):
                if "Run Dispatch" in (s.get("name") or "") and s.get("status") == "completed" and s.get("conclusion") == "success":
                    dur = _duration_secs(s.get("startedAt"), s.get("completedAt"))
                    if dur > 0:
                        secs_list.append(dur)
                        samples.append({"run_id": rid, "worker": j.get("name"), "step": s.get("name"), "dur": _fmt_secs(dur)})
    if not secs_list:
        return {"completed_phase_samples": 0}
    return {
        "completed_phase_samples": len(secs_list),
        "min_time": _fmt_secs(min(secs_list)),
        "avg_time": _fmt_secs(sum(secs_list) // len(secs_list)),
        "max_time": _fmt_secs(max(secs_list)),
        "recent": samples[:12],
    }


def _windows_invalid_path(path: str) -> bool:
    """True when a tracked path cannot be checked out on Windows/NTFS.

    These break `git clone`/`git archive` on the local development platform
    even though Linux CI is fine, so they must be caught before they land.
    """
    reserved = {"con", "prn", "aux", "nul"} | {f"com{i}" for i in range(1, 10)} | {
        f"lpt{i}" for i in range(1, 10)
    }
    for segment in path.split("/"):
        if not segment:
            continue
        if any(c in segment for c in '?*:"<>|'):
            return True
        if segment.endswith((".", " ")):
            return True
        if segment.split(".")[0].strip().lower() in reserved:
            return True
    return False


def _duplicate_live_targets(repo: str) -> dict[str, list[str]]:
    """Targets claimed by more than one live worker at the same time.

    Two phases of one package/app edit the same files, so the second push wins
    and the first worker's work is silently lost. Reporting it here turns that
    silent loss into a visible regression.
    """
    raw = _gh_json(f"repos/{repo}/contents/phases.json")
    if not raw or "content" not in raw:
        return {}
    try:
        data = json.loads(base64.b64decode("".join(raw["content"].split())).decode("utf-8"))
    except Exception:  # noqa: BLE001
        return {}
    live: dict[str, list[str]] = {}
    for phase in data.get("phases", []):
        if phase.get("status") != "in_progress":
            continue
        target = (
            phase.get("package")
            or phase.get("app")
            or phase.get("component")
            or phase.get("id")
        )
        if not target:
            continue
        live.setdefault(target, []).append(str(phase.get("claimed_by") or phase.get("id")))
    return {t: ws for t, ws in live.items() if len(ws) > 1}


def _model_incident_scan(repo: str, hours: int = 24, max_runs: int = 4) -> dict[str, Any]:
    """Count zero-work / stalled / no-claimable model incidents in recent worker runs.

    Downloads the log archive of the most recent worker.yml runs within the
    window and greps for the exact messages the dispatch engine emits.
    """
    patterns = {
        "zero_edit_turns": ["made zero workspace edits"],
        "consecutive_zero_edit": ["consecutive build models made zero workspace edits"],
        "stalled_terminated": ["stalled (no log/tree"],
        "no_claimable_stop": ["No claimable phase remains"],
        "review_failed": ["REVIEW_FAILED"],
        "models_exhausted": ["all models in chain exhausted"],
        "quota_errors": ["free usage limit", "FreeTierError", "quota exceeded", "insufficient quota"],
    }
    since = datetime.now(timezone.utc) - timedelta(hours=hours)
    p = subprocess.run(
        ["gh", "run", "list", "-R", repo, "--limit", "60", "--json",
         "databaseId,workflowName,createdAt"],
        capture_output=True, text=True,
    )
    out: dict[str, Any] = {"repo": repo, "hours": hours, "runs_scanned": 0, "incidents": {}, "affected_runs": []}
    if p.returncode != 0 or not p.stdout.strip():
        return out
    try:
        runs = json.loads(p.stdout)
    except Exception:
        return out
    picked = []
    for r in runs:
        if "Worker" not in (r.get("workflowName") or ""):
            continue
        ts = _parse_iso(r.get("createdAt"))
        if ts and ts >= since:
            picked.append(r)
    picked = picked[:max_runs]
    incidents: Counter[str] = Counter()
    affected: list[dict[str, Any]] = []
    for r in picked:
        rid = r.get("databaseId")
        tmp = None
        try:
            fd, tmp = tempfile.mkstemp(suffix=".zip")
            os.close(fd)
            with open(tmp, "wb") as fh:
                q = subprocess.run(
                    ["gh", "api", f"repos/{repo}/actions/runs/{rid}/logs"],
                    stdout=fh, stderr=subprocess.DEVNULL, timeout=120,
                )
            if q.returncode != 0:
                continue
            text = ""
            with zipfile.ZipFile(tmp) as z:
                for n in z.namelist():
                    if n.endswith((".txt", ".log")):
                        try:
                            text += z.read(n).decode("utf-8", "ignore")
                        except Exception:
                            pass
            runtime_text = "\n".join(
                ln for ln in text.splitlines() if "\x1b[36;1m" not in ln
            )
            hits: dict[str, int] = {}
            for key, pats in patterns.items():
                c = sum(runtime_text.count(pat) for pat in pats)
                if c:
                    hits[key] = c
                    incidents[key] += c
            if hits:
                affected.append({"run_id": rid, "created": r.get("createdAt"), "hits": hits})
        except Exception:
            continue
        finally:
            if tmp:
                try:
                    os.remove(tmp)
                except Exception:
                    pass
    out["runs_scanned"] = len(picked)
    out["incidents"] = dict(incidents)
    out["affected_runs"] = affected
    return out


def _rotation_quota_check(repo: str = "authorss81/rb-packages-ops", max_runs: int = 5) -> dict[str, Any]:
    """Verify 1-worker workflow termination on quota, API key rotation, and whether rotated keys load quota."""
    p = subprocess.run(
        ["gh", "run", "list", "-R", repo, "-w", "worker.yml", "--status", "completed",
         "--limit", str(max(25, max_runs * 5)), "--json", "databaseId,status,conclusion,createdAt,updatedAt"],
        capture_output=True, text=True,
    )
    out: dict[str, Any] = {
        "repo": repo,
        "runs_scanned": 0,
        "no_key_mode": False,
        "max_retry_wait_secs": 120,
        "workflow_terminate_ok": False,
        "api_key_rotation_ok": False,
        "new_quota_loaded": False,
        "status": "NO_RUNS",
        "key_slots_seen": [],
        "terminate_on_quota_runs": 0,
        "quota_exhausted_runs": 0,
        "quota_loaded_runs": 0,
        "all_keys_exhausted_hits": 0,
    }
    if p.returncode != 0 or not p.stdout.strip():
        return out
    try:
        all_runs = json.loads(p.stdout)
        runs = [
            r for r in all_runs
            if not (r.get("conclusion") == "cancelled" and _duration_secs(r.get("createdAt"), r.get("updatedAt")) < 120)
        ][:max_runs]
    except Exception:
        return out
    if not runs:
        return out

    def _inspect_run(r: dict[str, Any]) -> dict[str, Any]:
        rid = r.get("databaseId")
        concl = r.get("conclusion") or ""
        res = {"concl": concl, "slots": set(), "no_key": False, "term_ok": False, "exhausted": False, "loaded": False, "all_exhausted": False}
        tmp = None
        try:
            fd, tmp = tempfile.mkstemp(suffix=".zip")
            os.close(fd)
            ok = False
            for _ in range(2):
                with open(tmp, "wb") as fh:
                    q = subprocess.run(
                        ["gh", "api", f"repos/{repo}/actions/runs/{rid}/logs"],
                        stdout=fh, stderr=subprocess.DEVNULL, timeout=120,
                    )
                if q.returncode == 0 and os.path.getsize(tmp) > 0:
                    ok = True
                    break
            if not ok:
                return res
            text = ""
            with zipfile.ZipFile(tmp) as z:
                for n in z.namelist():
                    if n.endswith((".txt", ".log")):
                        try:
                            text += z.read(n).decode("utf-8", "ignore")
                        except Exception:
                            pass
            for m in re.finditer(r"(?:key slot |Execute Worker \d+ \(Key )(\d+)", text):
                res["slots"].add(int(m.group(1)))
            if "OPENCODE_NO_KEY" in text or "unset OPENCODE_API_KEY" in text:
                res["no_key"] = True
            if "Quota/infra limit reached on worker" in text and concl == "success":
                res["term_ok"] = True
            if "reported an exhausted key (quota/rate limit)" in text or "all models in chain exhausted" in text:
                res["exhausted"] = True
            if "completed turn cleanly" in text:
                res["loaded"] = True
            if re.search(r"All \d+ keys hit quota in a row", text):
                res["all_exhausted"] = True
        except Exception:
            pass
        finally:
            if tmp:
                try:
                    os.remove(tmp)
                except Exception:
                    pass
        return res

    with ThreadPoolExecutor(max_workers=2) as rex:
        results = list(rex.map(_inspect_run, runs))

    slots: set[int] = set()
    no_key_runs = 0
    term_ok = 0
    exhausted = 0
    loaded = 0
    all_ex = 0
    for r in results:
        slots.update(r["slots"])
        no_key_runs += int(r["no_key"])
        term_ok += int(r["term_ok"])
        exhausted += int(r["exhausted"])
        loaded += int(r["loaded"])
        all_ex += int(r["all_exhausted"])

    no_key_mode = no_key_runs > 0
    wf_term = (term_ok > 0) or (no_key_mode and exhausted == 0)
    rot_ok = True if no_key_mode else (len(slots) >= 2)
    quota_ok = loaded > 0
    if no_key_mode:
        if quota_ok or exhausted == 0:
            status = "OK"
        else:
            status = "NO_KEY_QUOTA_EXHAUSTED"
    elif wf_term and rot_ok and quota_ok:
        status = "OK"
    elif wf_term and rot_ok and not quota_ok:
        status = "QUOTA_EXHAUSTED"
    else:
        status = "ROTATION_ERROR"

    out.update({
        "runs_scanned": len(results),
        "no_key_mode": no_key_mode,
        "workflow_terminate_ok": wf_term,
        "api_key_rotation_ok": rot_ok,
        "new_quota_loaded": quota_ok,
        "status": status,
        "key_slots_seen": sorted(slots),
        "terminate_on_quota_runs": term_ok,
        "quota_exhausted_runs": exhausted,
        "quota_loaded_runs": loaded,
        "all_keys_exhausted_hits": all_ex,
    })
    return out


def _domain_breakdown(names: list[str]) -> dict[str, int]:
    prefixes = Counter()
    for n in names:
        head = n.split("_")[0] if "_" in n else "other"
        prefixes[head] += 1
    return dict(prefixes.most_common())


def _stem_of(n: str) -> str:
    tok_map = {"sim": "similarity", "qs": "querystring", "tmpl": "template", "cfg": "config", "enc": "encode", "dec": "decode", "fmt": "format", "util": "utils"}
    drop_sufs = {"parse", "parser", "validate", "validator", "match", "matcher", "checksum", "similarity", "sieve", "codec", "encode", "decode", "format", "formatter", "builder", "utils", "util", "helper", "helpers", "hash", "addr", "style", "header", "compare"}
    domains = {"ai", "cli", "crypto", "data", "math", "media", "net", "stats", "sys", "web"}
    raw = n.lower().replace("-", "_").replace("query_string", "querystring")
    toks = [tok_map.get(t, t) for t in raw.split("_") if t]
    if len(toks) > 1 and toks[0] in domains:
        toks = toks[1:]
    if len(toks) > 1:
        core = [t[:-1] if len(t) > 3 and t.endswith("s") and not t.endswith("ss") else t for t in toks if t not in drop_sufs]
        if not core:
            core = toks
        return "".join(sorted(core))
    return "".join(toks) if toks else raw


def _detect_similar_names(names: list[str]) -> list[dict[str, Any]]:
    groups: dict[str, list[str]] = {}
    for n in names:
        groups.setdefault(_stem_of(n), []).append(n)
    return [{"stem": k, "names": sorted(v)} for k, v in sorted(groups.items()) if len(v) > 1]


def _check_org_restored() -> dict[str, Any]:
    p = subprocess.run(["gh", "workflow", "run", "smoke_test.yml", "-R", "rb-pkg-math/ops"], capture_output=True, text=True)
    return {"restored": p.returncode == 0, "rc": p.returncode, "err": p.stderr.strip()[:140]}


def _compute_delta(cur_snap: dict[str, Any], save: bool) -> dict[str, Any]:
    prev: dict[str, Any] | None = None
    if SNAPSHOT_PATH.exists():
        try:
            prev = json.loads(SNAPSHOT_PATH.read_text(encoding="utf-8"))
        except Exception:
            prev = None

    if save and (cur_snap.get("packages") or cur_snap.get("rbops_done")):
        try:
            SNAPSHOT_PATH.write_text(json.dumps(cur_snap, indent=2), encoding="utf-8")
        except Exception:
            pass

    if not prev:
        return {"first_run": True, "snapshot_path": str(SNAPSHOT_PATH)}

    def _slice_transitions(prev_map: dict, cur_map: dict) -> tuple[dict[str, int], list[str]]:
        counts: dict[str, int] = {}
        details: list[str] = []
        for name in sorted(set(prev_map) | set(cur_map)):
            old_s = int(prev_map.get(name, 0) or 0)
            new_s = int(cur_map.get(name, 0) or 0)
            if new_s > old_s:
                key = f"{old_s}->{new_s}"
                counts[key] = counts.get(key, 0) + 1
                details.append(f"{name}: {key}")
        return counts, details

    elapsed = _duration_secs(prev.get("timestamp"), cur_snap.get("timestamp"))
    prev_pkgs = set(prev.get("packages", []))
    cur_pkgs = set(cur_snap.get("packages", []))
    prev_apps = set(prev.get("apps", []))
    cur_apps = set(cur_snap.get("apps", []))
    prev_lean = set(prev.get("lean_proofs", []))
    cur_lean = set(cur_snap.get("lean_proofs", []))
    prev_rbops = set(prev.get("rbops_done", []))
    cur_rbops = set(cur_snap.get("rbops_done", []))
    new_pkgs = sorted(cur_pkgs - prev_pkgs)
    new_apps = sorted(cur_apps - prev_apps)
    pkg_delta = cur_snap.get("pkg_completed", 0) - prev.get("pkg_completed", 0)
    hrs = elapsed / 3600.0 if elapsed > 0 else 0.0

    prev_ts = prev.get("timestamp")
    cur_ts = cur_snap.get("timestamp")
    elapsed_str = _fmt_secs(elapsed)
    pkg_new_cnt = len(new_pkgs)
    app_new_cnt = len(new_apps)
    lean_new_cnt = len(cur_lean) - len(prev_lean)
    pkg_tr_counts, pkg_tr_details = _slice_transitions(prev.get("pkg_slices", {}), cur_snap.get("pkg_slices", {}))
    app_tr_counts, app_tr_details = _slice_transitions(prev.get("app_slices", {}), cur_snap.get("app_slices", {}))
    pkg_tr_str = ", ".join(f"{k}: {v}" for k, v in sorted(pkg_tr_counts.items()))
    app_tr_str = ", ".join(f"{k}: {v}" for k, v in sorted(app_tr_counts.items()))
    tr_parts = []
    if pkg_tr_str:
        tr_parts.append(f"pkg slices [{pkg_tr_str}]")
    if app_tr_str:
        tr_parts.append(f"app slices [{app_tr_str}]")
    tr_suffix = ("; " + "; ".join(tr_parts)) if tr_parts else ""
    pkg_hardened_delta = cur_snap.get("pkg_hardening_completed", 0) - prev.get("pkg_hardening_completed", 0)
    app_hardened_delta = cur_snap.get("app_hardening_completed", 0) - prev.get("app_hardening_completed", 0)
    total_hardened_delta = pkg_hardened_delta + app_hardened_delta
    new_pkgs_per_hr = round(pkg_new_cnt / hrs, 2) if hrs > 0 else 0.0
    slices_hardened_per_hr = round(total_hardened_delta / hrs, 2) if hrs > 0 else 0.0

    rbops_delta = len(cur_rbops) - len(prev_rbops)
    gui_comp_delta = cur_snap.get("gui_components", 0) - prev.get("gui_components", 0)
    gui_ph_delta = cur_snap.get("gui_completed", 0) - prev.get("gui_completed", 0)
    ide_files_delta = cur_snap.get("ide_files", 0) - prev.get("ide_files", 0)
    ide_ph_delta = cur_snap.get("ide_completed", 0) - prev.get("ide_completed", 0)
    rbl_os_files_delta = cur_snap.get("rbl_os_files", 0) - prev.get("rbl_os_files", 0)
    rbl_os_ph_delta = cur_snap.get("rbl_os_completed", 0) - prev.get("rbl_os_completed", 0)

    return {
        "prev_timestamp": prev_ts,
        "cur_timestamp": cur_ts,
        "time_window": f"{prev_ts} -> {cur_ts} ({elapsed_str})",
        "elapsed": elapsed_str,
        "elapsed_secs": elapsed,
        "window_summary": (
            f"In {elapsed_str} ({prev_ts} -> {cur_ts}): "
            f"+{pkg_new_cnt} packages ({new_pkgs_per_hr}/hr), "
            f"+{total_hardened_delta} slices hardened (pkg +{pkg_hardened_delta}, app +{app_hardened_delta}; {slices_hardened_per_hr}/hr), "
            f"+{rbops_delta} rbops phases completed ({len(cur_rbops)} done), "
            f"+{rbl_os_ph_delta} rbl-os phases ({cur_snap.get('rbl_os_completed', 0)} done, +{rbl_os_files_delta} files/{cur_snap.get('rbl_os_files', 0)} total), "
            f"+{gui_ph_delta} gui phases ({cur_snap.get('gui_completed', 0)} done, +{gui_comp_delta} comps/{cur_snap.get('gui_components', 0)} total), "
            f"+{ide_ph_delta} ide phases ({cur_snap.get('ide_completed', 0)} done, +{ide_files_delta} files/{cur_snap.get('ide_files', 0)} total), "
            f"+{app_new_cnt} apps, +{lean_new_cnt} lean proofs, +{pkg_delta} pkg phases{tr_suffix}"
        ),
        "slices_hardened_this_window": {
            "total": total_hardened_delta,
            "pkg": pkg_hardened_delta,
            "app": app_hardened_delta,
        },
        "packages_before": len(prev_pkgs),
        "packages_now": len(cur_pkgs),
        "new_packages": new_pkgs,
        "removed_packages": sorted(prev_pkgs - cur_pkgs),
        "apps_before": len(prev_apps),
        "apps_now": len(cur_apps),
        "new_apps": new_apps,
        "lean_proofs_before": len(prev_lean),
        "lean_proofs_now": len(cur_lean),
        "new_lean_proofs": sorted(cur_lean - prev_lean),
        "rbops_done_before": len(prev_rbops),
        "rbops_done_now": len(cur_rbops),
        "rbops_done_delta": rbops_delta,
        "new_rbops_done": sorted(cur_rbops - prev_rbops),
        "rbos_files_before": prev.get("rbos_file_count", 0),
        "rbos_files_now": cur_snap.get("rbos_file_count", 0),
        "rbos_files_delta": cur_snap.get("rbos_file_count", 0) - prev.get("rbos_file_count", 0),
        "pkg_completed_before": prev.get("pkg_completed", 0),
        "pkg_completed_now": cur_snap.get("pkg_completed", 0),
        "pkg_completed_delta": pkg_delta,
        "pkg_new_completed_delta": cur_snap.get("pkg_new_completed", 0) - prev.get("pkg_new_completed", 0),
        "pkg_hardening_completed_delta": cur_snap.get("pkg_hardening_completed", 0) - prev.get("pkg_hardening_completed", 0),
        "pkg_total_slices_before": prev.get("pkg_total_slices", 0),
        "pkg_total_slices_now": cur_snap.get("pkg_total_slices", 0),
        "pkg_total_slices_delta": cur_snap.get("pkg_total_slices", 0) - prev.get("pkg_total_slices", 0),
        "pkg_slice_dist_before": prev.get("pkg_slice_dist", {}),
        "pkg_slice_dist_now": cur_snap.get("pkg_slice_dist", {}),
        "pkg_slice_transitions": pkg_tr_counts,
        "pkg_transition_details": pkg_tr_details,
        "pkg_slices_3plus_delta": cur_snap.get("pkg_slices_3plus", 0) - prev.get("pkg_slices_3plus", 0),
        "app_completed_before": prev.get("app_completed", 0),
        "app_completed_now": cur_snap.get("app_completed", 0),
        "app_completed_delta": cur_snap.get("app_completed", 0) - prev.get("app_completed", 0),
        "app_hardening_completed_delta": cur_snap.get("app_hardening_completed", 0) - prev.get("app_hardening_completed", 0),
        "app_total_slices_delta": cur_snap.get("app_total_slices", 0) - prev.get("app_total_slices", 0),
        "app_slice_transitions": app_tr_counts,
        "app_transition_details": app_tr_details,
        "app_slices_3plus_delta": cur_snap.get("app_slices_3plus", 0) - prev.get("app_slices_3plus", 0),
        "gui_components_before": prev.get("gui_components", 0),
        "gui_components_now": cur_snap.get("gui_components", 0),
        "gui_components_delta": gui_comp_delta,
        "gui_completed_before": prev.get("gui_completed", 0),
        "gui_completed_now": cur_snap.get("gui_completed", 0),
        "gui_completed_delta": gui_ph_delta,
        "ide_files_before": prev.get("ide_files", 0),
        "ide_files_now": cur_snap.get("ide_files", 0),
        "ide_files_delta": ide_files_delta,
        "ide_completed_before": prev.get("ide_completed", 0),
        "ide_completed_now": cur_snap.get("ide_completed", 0),
        "ide_completed_delta": ide_ph_delta,
        "rbl_os_files_before": prev.get("rbl_os_files", 0),
        "rbl_os_files_now": cur_snap.get("rbl_os_files", 0),
        "rbl_os_files_delta": rbl_os_files_delta,
        "rbl_os_completed_before": prev.get("rbl_os_completed", 0),
        "rbl_os_completed_now": cur_snap.get("rbl_os_completed", 0),
        "rbl_os_completed_delta": rbl_os_ph_delta,
        "new_packages_per_hour": new_pkgs_per_hr,
        "slices_hardened_per_hour": slices_hardened_per_hr,
        "pkg_phases_per_hour": round(pkg_delta / hrs, 2) if hrs > 0 else 0.0,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description="Redblue ecosystem progress auditor")
    parser.add_argument("--no-save", action="store_true", help="Do not update the local delta snapshot")
    parser.add_argument("--incident-hours", type=int, default=24, help="Window (hours) for worker zero-work/stall incident scan")
    parser.add_argument("--incident-runs", type=int, default=4, help="Max recent worker runs per repo to scan for incidents")
    args = parser.parse_args()

    now_iso = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")

    with ThreadPoolExecutor(max_workers=20) as ex:
        f_pkgs_t = ex.submit(_tree_blobs, "authorss81/rb-packages")
        f_pkgs_ph = ex.submit(_phases_detail, "authorss81/rb-packages-ops", "package")
        f_pkgs_r = ex.submit(_workflow_runs_summary, "authorss81/rb-packages-ops", 100)
        f_pkgs_c24 = ex.submit(_commits_24h, "authorss81/rb-packages")
        f_pkgs_prs = ex.submit(_open_prs_count, "authorss81/rb-packages")
        f_rbpkg_t = ex.submit(_tree_paths, "authorss81/rb-pkg")

        f_apps_t = ex.submit(_tree_paths, "authorss81/rb-apps")
        f_apps_ph = ex.submit(_phases_detail, "authorss81/rb-apps-ops", "app")
        f_apps_r = ex.submit(_workflow_runs_summary, "authorss81/rb-apps-ops", 100)
        f_apps_c24 = ex.submit(_commits_24h, "authorss81/rb-apps")
        f_apps_prs = ex.submit(_open_prs_count, "authorss81/rb-apps")

        f_rbos_t = ex.submit(_tree_paths, "authorss81/rbos")
        f_rbos_ph = ex.submit(_phases_detail, "authorss81/rbos-ops", "component")
        f_rbos_r = ex.submit(_workflow_runs_summary, "authorss81/rbos-ops", 100)
        f_rbos_c24 = ex.submit(_commits_24h, "authorss81/rbos")

        f_rean_t = ex.submit(_tree_paths, "rb-lean/rean")
        f_rean_ph = ex.submit(_phases_detail, "rb-lean/rean-ops", "component")
        f_rean_r = ex.submit(_workflow_runs_summary, "rb-lean/rean-ops", 100)

        f_ide_r = ex.submit(_workflow_runs_summary, "authorss81/rb-ide-ops", 50)
        f_gui_t = ex.submit(_tree_paths, "rbl-gui/gui")
        f_gui_ph = ex.submit(_phases_detail, "rbl-gui/ops", "component")
        f_gui_r = ex.submit(_workflow_runs_summary, "rbl-gui/ops", 100)
        f_gui_c24 = ex.submit(_commits_24h, "rbl-gui/gui")
        f_gui_repo_r = ex.submit(_workflow_runs_summary, "rbl-gui/gui", 50)
        f_ide2_t = ex.submit(_tree_paths, "rbl-ide/ide")
        f_ide2_ph = ex.submit(_phases_detail, "rbl-ide/ops", "component")
        f_ide2_c24 = ex.submit(_commits_24h, "rbl-ide/ide")
        f_os2_t = ex.submit(_tree_paths, "rbl-os/rbos")
        f_os2_ph = ex.submit(_phases_detail, "rbl-os/ops", "component")
        f_os2_c24 = ex.submit(_commits_24h, "rbl-os/rbos")
        f_rbos_repo_r = ex.submit(_workflow_runs_summary, "authorss81/rbos", 50)
        f_pkgs_repo_r = ex.submit(_workflow_runs_summary, "authorss81/rb-packages", 50)
        f_apps_repo_r = ex.submit(_workflow_runs_summary, "authorss81/rb-apps", 50)
        f_rean_repo_r = ex.submit(_workflow_runs_summary, "rb-lean/rean", 50)
        f_rbops_t = ex.submit(_tree_paths, "authorss81/rbops")
        f_rbops_r = ex.submit(_workflow_runs_summary, "authorss81/rbops", 100)
        f_rbos_mk = ex.submit(_check_rbos_makefile)
        f_rbos_gi = ex.submit(_check_rbos_gitignore)
        f_rb_r = ex.submit(_workflow_runs_summary, "authorss81/redblue", 100)
        f_rb_prs = ex.submit(_open_prs_count, "authorss81/redblue")
        f_org = ex.submit(_check_org_restored)

        extra_waste_slugs = [
            "authorss81/rb-pkg",
            "authorss81/rb-ide",
            "rbl-ide/ops",
            "rbl-ide/ide",
            "rbl-os/ops",
            "rbl-os/rbos",
            "rb-pkg-sys/ops",
            "rb-pkg-web/ops",
            "rb-pkg-net/ops",
            "rb-pkg-data/ops",
            "rb-pkg-math/ops",
            "rb-pkg-ai/ops",
            "rb-pkg-crypto/ops",
            "rb-pkg-media/ops",
            "rb-pkg-cli/ops",
            "rb-apps-org/ops",
            "rb-pkg-sys/rb-pkg-sys",
            "rb-pkg-web/rb-pkg-web",
            "rb-pkg-net/rb-pkg-net",
            "rb-apps-org/apps",
        ]
        f_extra_waste = {s: ex.submit(_workflow_runs_summary, s, 50) for s in extra_waste_slugs}

        incident_repos = [
            "authorss81/rb-packages-ops",
            "authorss81/rb-apps-ops",
            "authorss81/rbos-ops",
            "rb-apps-org/ops",
            "rb-pkg-sys/ops",
            "rb-pkg-web/ops",
            "rb-pkg-net/ops",
            "rb-pkg-data/ops",
            "rb-pkg-math/ops",
            "rb-pkg-ai/ops",
            "rb-pkg-crypto/ops",
            "rb-pkg-media/ops",
            "rb-pkg-cli/ops",
        ]
        f_incidents = {
            s: ex.submit(_model_incident_scan, s, args.incident_hours, args.incident_runs)
            for s in incident_repos
        }

    pkg_blobs = f_pkgs_t.result()
    pkg_paths = [x["path"] for x in pkg_blobs]
    empty_pkg_rb = sorted([x["path"] for x in pkg_blobs if x["path"].startswith("packages/") and x["path"].endswith((".rbl", ".redblue", ".rb")) and x.get("size", 1) == 0])
    pkgs = sorted({p.split("/")[1] for p in pkg_paths if p.startswith("packages/") and not p.endswith(".gitkeep")})
    app_paths = f_apps_t.result()
    apps = sorted({p.split("/")[1] for p in app_paths if p.startswith("apps/") and not p.endswith(".gitkeep")})
    rbpkg_f = f_rbpkg_t.result()
    rbos_all = f_rbos_t.result()
    rbos_f = [p for p in rbos_all if (p.startswith("sim/") or p.startswith("kernel/") or p.startswith("modules/")) and not p.endswith(".gitkeep")]
    rean_all = f_rean_t.result()
    rean_lean = sorted([p for p in rean_all if p.startswith("lean/") and p.endswith(".lean")])

    allowed_roots = {
        ".gitignore", ".gitattributes", ".coderabbit.yaml", ".github", "README.md", "AGENTS.md",
        "LICENSE", "opencode.json", "Makefile", "Cargo.toml", "Cargo.lock", "run_tests.rb",
        "lakefile.lean", "lean-toolchain", "rb.toml", "redblue.manifest", "apps", "packages",
        "docs", "tests", "src", "sim", "kernel", "fs", "userland", "desktop", "modules",
        "tools", "lean", "theorems", "ops-core",
    }
    stray_weird_files: dict[str, list[str]] = {}
    for rname, plist in (("rb-packages", pkg_paths), ("rb-apps", app_paths), ("rbos", rbos_all), ("rean", rean_all)):
        bad = []
        for p in plist:
            top = p.split("/")[0]
            if (
                ("/" not in p and top not in allowed_roots)
                or any(ord(c) < 32 or ord(c) == 127 or ord(c) > 126 for c in p)
                or _windows_invalid_path(p)
            ):
                bad.append(repr(p) if any(ord(c) < 32 or ord(c) > 126 for c in p) else p)
        if bad:
            stray_weird_files[rname] = bad[:20]
    dup_live_targets: dict[str, dict[str, list[str]]] = {}
    for rname, rslug in (
        ("rb-packages", "authorss81/rb-packages-ops"),
        ("rb-apps", "authorss81/rb-apps-ops"),
        ("rbos", "authorss81/rbos-ops"),
    ):
        found = _duplicate_live_targets(rslug)
        if found:
            dup_live_targets[rname] = found
    if dup_live_targets:
        regressions_detected.append(
            f"two live workers claimed the same target (the second push silently wins): {dup_live_targets}"
        )

    rbos_subsystems = {
        "kernel": sum(1 for p in rbos_all if p.startswith("kernel/") and not p.endswith(".gitkeep")),
        "fs": sum(1 for p in rbos_all if p.startswith("fs/") and not p.endswith(".gitkeep")),
        "userland": sum(1 for p in rbos_all if p.startswith("userland/") and not p.endswith(".gitkeep")),
        "desktop": sum(1 for p in rbos_all if p.startswith("desktop/") and not p.endswith(".gitkeep")),
        "sim": sum(1 for p in rbos_all if p.startswith("sim/") and not p.endswith(".gitkeep")),
        "tests": sum(1 for p in rbos_all if p.startswith("tests/") and not p.endswith(".gitkeep")),
        "modules": sum(1 for p in rbos_all if p.startswith("modules/") and not p.endswith(".gitkeep")),
    }
    rbops_p = f_rbops_t.result()
    rbops_done = sorted([p for p in rbops_p if p.startswith("phases/phase-") and p.endswith("/.done")])
    rbops_blk = sorted([p for p in rbops_p if p.startswith("phases/phase-") and p.endswith("/.blocked")])

    pkgs_ph = f_pkgs_ph.result() or {}
    apps_ph = f_apps_ph.result() or {}
    pkg_slice_map = pkgs_ph.pop("_slice_map", {})
    app_slice_map = apps_ph.pop("_slice_map", {})

    runs_map = {
        "redblue": f_rb_r.result(),
        "rbops": f_rbops_r.result(),
        "rb_packages_ops": f_pkgs_r.result(),
        "rb_packages": f_pkgs_repo_r.result(),
        "rb_apps_ops": f_apps_r.result(),
        "rb_apps": f_apps_repo_r.result(),
        "rbos_ops": f_rbos_r.result(),
        "rbos": f_rbos_repo_r.result(),
        "rean_ops": f_rean_r.result(),
        "rean": f_rean_repo_r.result(),
        "rb_ide_ops": f_ide_r.result(),
        "rbl_gui_ops": f_gui_r.result(),
        "rbl_gui": f_gui_repo_r.result(),
    }
    for slug, fut in f_extra_waste.items():
        runs_map[slug] = fut.result()

    repo_slugs = {
        "redblue": "authorss81/redblue",
        "rbops": "authorss81/rbops",
        "rb_packages_ops": "authorss81/rb-packages-ops",
        "rb_packages": "authorss81/rb-packages",
        "rb_apps_ops": "authorss81/rb-apps-ops",
        "rb_apps": "authorss81/rb-apps",
        "rbos_ops": "authorss81/rbos-ops",
        "rbos": "authorss81/rbos",
        "rean_ops": "rb-lean/rean-ops",
        "rean": "rb-lean/rean",
        "rb_ide_ops": "authorss81/rb-ide-ops",
        "rbl_gui_ops": "rbl-gui/ops",
        "rbl_gui": "rbl-gui/gui",
    }
    def _open_prs_and_issues() -> dict:
        repos = [
            "authorss81/redblue", "authorss81/rbops", "authorss81/rb-packages", "authorss81/rb-packages-ops",
            "authorss81/rb-apps", "authorss81/rb-apps-ops", "authorss81/rbos", "authorss81/rbos-ops",
            "rb-lean/rean", "rb-lean/rean-ops", "authorss81/rb-ide", "authorss81/rb-ide-ops",
            "rbl-gui/gui", "rbl-gui/ops", "authorss81/rb-pkg",
        ]
        out: dict[str, dict] = {}
        def _fetch_one(repo: str) -> tuple[str, dict]:
            prs, issues = [], []
            try:
                r1 = subprocess.run(["gh", "pr", "list", "-R", repo, "--state", "open", "--json", "number,title,author,createdAt,url"], capture_output=True, text=True, timeout=30)
                if r1.returncode == 0 and r1.stdout.strip():
                    prs = json.loads(r1.stdout)
            except Exception:
                pass
            try:
                r2 = subprocess.run(["gh", "issue", "list", "-R", repo, "--state", "open", "--json", "number,title,author,createdAt,labels,url"], capture_output=True, text=True, timeout=30)
                if r2.returncode == 0 and r2.stdout.strip():
                    issues = json.loads(r2.stdout)
            except Exception:
                pass
            return repo, {"open_prs": prs, "open_issues": issues}
        with ThreadPoolExecutor(max_workers=13) as pex:
            for repo, res in pex.map(_fetch_one, repos):
                if res["open_prs"] or res["open_issues"]:
                    out[repo] = res
        return out

    with ThreadPoolExecutor(max_workers=8) as fex:
        diag_futs = {k: fex.submit(_failure_diagnostics, repo_slugs[k], runs_map[k]["grouped"]) for k in repo_slugs}
        f_pkg_timings = fex.submit(_worker_phase_timings, "authorss81/rb-packages-ops", runs_map["rb_packages_ops"]["grouped"])
        f_app_timings = fex.submit(_worker_phase_timings, "authorss81/rb-apps-ops", runs_map["rb_apps_ops"]["grouped"])
        f_prs_issues = fex.submit(_open_prs_and_issues)
        f_rot_quota = fex.submit(_rotation_quota_check, "authorss81/rb-packages-ops", 5)
    failure_details = {k: fut.result() for k, fut in diag_futs.items() if fut.result()}
    open_prs_issues = f_prs_issues.result()
    for _iss in (open_prs_issues.get("authorss81/rbops", {}) or {}).get("issues", []):
        if "Nightly Corpus Regression:" in (_iss.get("title") or ""):
            regressions_detected.append(
                f"IMMEDIATE PRIORITY: {_iss.get('title')} (authorss81/rbops#{_iss.get('number')})"
            )
    rot_quota_check = f_rot_quota.result()

    total_wasted_secs = sum(v["waste"].get("wasted_secs", 0) for v in runs_map.values() if v.get("waste"))
    total_success_secs = sum(v["waste"].get("success_secs", 0) for v in runs_map.values() if v.get("waste"))
    total_failed = sum(v["waste"].get("failed_runs", 0) for v in runs_map.values() if v.get("waste"))
    total_cancelled = sum(v["waste"].get("cancelled_runs", 0) for v in runs_map.values() if v.get("waste"))
    total_timed_out = sum(v["waste"].get("timed_out_runs", 0) for v in runs_map.values() if v.get("waste"))

    gui_t = f_gui_t.result()
    gui_ph = f_gui_ph.result() or {}
    gui_ph.pop("_slice_map", None)
    gui_components_cnt = len({p.split("/")[1] for p in gui_t if p.startswith("components/") and p.count("/") >= 2})
    ide2_t = [p for p in f_ide2_t.result() if not p.endswith(".gitkeep")]
    ide2_ph = f_ide2_ph.result() or {}
    ide2_ph.pop("_slice_map", None)
    os2_t = [p for p in f_os2_t.result() if not p.endswith(".gitkeep")]
    os2_ph = f_os2_ph.result() or {}
    os2_ph.pop("_slice_map", None)

    cur_snap = {
        "timestamp": now_iso,
        "packages": pkgs,
        "apps": apps,
        "lean_proofs": rean_lean,
        "rbops_done": rbops_done,
        "rbos_file_count": len(rbos_f),
        "gui_components": gui_components_cnt,
        "gui_completed": (gui_ph.get("counts") or {}).get("completed", 0),
        "ide_files": len(ide2_t),
        "ide_completed": (ide2_ph.get("counts") or {}).get("completed", 0),
        "rbl_os_files": len(os2_t),
        "rbl_os_completed": (os2_ph.get("counts") or {}).get("completed", 0),
        "pkg_completed": (pkgs_ph.get("counts") or {}).get("completed", 0),
        "pkg_new_completed": pkgs_ph.get("new_completed", 0),
        "pkg_hardening_completed": pkgs_ph.get("hardening_completed", 0),
        "pkg_total_slices": pkgs_ph.get("total_completed_slices", 0),
        "pkg_slice_dist": pkgs_ph.get("slice_dist", {}),
        "pkg_slices": pkg_slice_map,
        "pkg_slices_3plus": pkgs_ph.get("slices_3plus_count", 0),
        "app_completed": (apps_ph.get("counts") or {}).get("completed", 0),
        "app_hardening_completed": apps_ph.get("hardening_completed", 0),
        "app_total_slices": apps_ph.get("total_completed_slices", 0),
        "app_slices": app_slice_map,
        "app_slices_3plus": apps_ph.get("slices_3plus_count", 0),
    }

    indexed_pkg_names = {Path(p).stem for p in rbpkg_f if p.startswith("index/") and p.endswith(".json")}
    unindexed_pkgs = sorted(set(pkgs) - indexed_pkg_names)
    rbos_ph = f_rbos_ph.result() or {}
    rbos_ph.pop("_slice_map", None)
    rean_ph = f_rean_ph.result() or {}
    rean_ph.pop("_slice_map", None)

    delta_info = _compute_delta(cur_snap, save=not args.no_save)
    if not delta_info.get("first_run"):
        prev_dt = _parse_iso(delta_info.get("prev_timestamp"))
        cur_dt = _parse_iso(delta_info.get("cur_timestamp"))
        win_wasted_secs = 0
        win_success_secs = 0
        win_failed = 0
        win_cancelled = 0
        win_timed_out = 0
        if prev_dt and cur_dt:
            for v in runs_map.values():
                for fr in v.get("finished_runs", []):
                    dt = _parse_iso(fr.get("at"))
                    if dt and prev_dt <= dt <= cur_dt:
                        c = fr.get("conclusion")
                        s = int(fr.get("secs") or 0)
                        if c == "success":
                            win_success_secs += s
                        else:
                            win_wasted_secs += s
                            if c == "failure":
                                win_failed += 1
                            elif c == "cancelled":
                                win_cancelled += 1
                            elif c == "timed_out":
                                win_timed_out += 1
        win_total = win_wasted_secs + win_success_secs
        win_waste_pct = round((win_wasted_secs * 100.0) / win_total, 1) if win_total else 0.0
        delta_info["wasted_secs_this_window"] = win_wasted_secs
        delta_info["wasted_time_this_window"] = _fmt_secs(win_wasted_secs)
        delta_info["success_secs_this_window"] = win_success_secs
        delta_info["success_time_this_window"] = _fmt_secs(win_success_secs)
        delta_info["waste_pct_this_window"] = win_waste_pct
        delta_info["failed_runs_this_window"] = win_failed
        delta_info["cancelled_runs_this_window"] = win_cancelled
        delta_info["timed_out_runs_this_window"] = win_timed_out
        delta_info["total_runner_time_this_window"] = _fmt_secs(win_wasted_secs + win_success_secs)
        if delta_info.get("window_summary"):
            delta_info["window_summary"] += f", wasted {_fmt_secs(win_wasted_secs)} runner-time of {_fmt_secs(win_wasted_secs + win_success_secs)} total ({win_waste_pct}% waste)"
    rbos_mk = f_rbos_mk.result()
    rbos_gi = f_rbos_gi.result()
    model_incidents: dict[str, Any] = {}
    for _slug, _fut in f_incidents.items():
        try:
            _r = _fut.result()
        except Exception:
            continue
        if _r.get("incidents"):
            model_incidents[_slug] = _r
    regressions_detected: list[str] = []
    if rot_quota_check.get("status") not in ("OK", "NO_RUNS"):
        regressions_detected.append(
            f"workflow rotation/quota check ({rot_quota_check.get('repo')}): {rot_quota_check.get('status')} "
            f"(term_ok={rot_quota_check.get('workflow_terminate_ok')}, "
            f"rot_ok={rot_quota_check.get('api_key_rotation_ok')}, "
            f"quota_loaded={rot_quota_check.get('new_quota_loaded')}, "
            f"slots={rot_quota_check.get('key_slots_seen')})"
        )
    if not rbos_mk.get("ok"):
        regressions_detected.append(f"rbos Makefile regression: lines={rbos_mk.get('lines')}, has_iso={rbos_mk.get('has_iso')}, has_sim_test={rbos_mk.get('has_sim_test')}")
    if not rbos_gi.get("ok"):
        regressions_detected.append(f"rbos .gitignore missing build-hygiene rules: {rbos_gi.get('missing')}")
    if empty_pkg_rb:
        regressions_detected.append(f"empty .rb files in rb-packages: {empty_pkg_rb[:10]}")
    if stray_weird_files:
        regressions_detected.append(f"stray/weird filenames detected: {stray_weird_files}")
    for _slug, _r in model_incidents.items():
        _bad = {
            k: v for k, v in _r.get("incidents", {}).items()
            if k in ("consecutive_zero_edit", "stalled_terminated", "no_claimable_stop", "models_exhausted")
        }
        if _bad:
            regressions_detected.append(
                f"worker incidents in {_slug} (last {_r.get('hours')}h, {_r.get('runs_scanned')} runs): {_bad}"
            )
    for label, detail in (("rb-packages", pkgs_ph), ("rb-apps", apps_ph), ("rbos", rbos_ph), ("rean", rean_ph), ("rbl-gui", f_gui_ph.result())):
        _counts = detail.get("counts") or {}
        for _st in ("needs_human", "blocked_infra", "blocked_permanent"):
            if _counts.get(_st, 0) > 0:
                regressions_detected.append(f"{label} has {_counts[_st]} {_st} phase(s)")
        if detail.get("duplicate_target_concurrency"):
            regressions_detected.append(
                f"two workers on one target in {label}: {detail['duplicate_target_concurrency']}"
            )
        if detail.get("duplicate_pending_targets"):
            regressions_detected.append(
                f"duplicate pending phases per target in {label}: {detail['duplicate_pending_targets']}"
            )
    for label, detail in (("rb-packages", pkgs_ph), ("rb-apps", apps_ph)):
        pending_total = (detail.get("counts") or {}).get("pending", 0)
        if pending_total and detail.get("pending_new", 0) == 0:
            regressions_detected.append(
                f"{label} queue has 0 new-target phases: {pending_total} pending, "
                f"{detail.get('pending_hardening', 0)} hardening, {detail.get('pending_rework', 0)} rework"
            )
    if delta_info.get("removed_packages"):
        regressions_detected.append(f"packages removed since last check: {delta_info['removed_packages']}")
    if delta_info.get("rbos_files_delta", 0) < 0:
        regressions_detected.append(f"rbos file count dropped by {delta_info['rbos_files_delta']}")
    rb_ci_latest = next((r for r in runs_map["redblue"]["grouped"].get("CI", []) if r.get("status") == "completed"), None)
    if rb_ci_latest and rb_ci_latest.get("conclusion") not in ("success", "cancelled"):
        regressions_detected.append(f"redblue latest completed CI failed (run {rb_ci_latest.get('id')})")
    rb_rel_latest = next((r for r in runs_map["redblue"]["grouped"].get("release", []) if r.get("status") == "completed"), None)
    if rb_rel_latest and rb_rel_latest.get("conclusion") != "success":
        regressions_detected.append(f"redblue latest release workflow failed/cancelled (run {rb_rel_latest.get('id')}: {rb_rel_latest.get('conclusion')})")
    rbops_completed = [r for r in runs_map["rbops"]["grouped"].get("rbops", []) if r.get("status") == "completed"][:3]
    if rbops_completed and all(r.get("conclusion") != "success" for r in rbops_completed):
        regressions_detected.append(f"rbops pipeline stalled: latest {len(rbops_completed)} completed rbops runs did not succeed ({[r.get('conclusion') for r in rbops_completed]})")
    rbops_review_quota_loop: list[int] = []
    rbops_non_ok = [r for r in rbops_completed if r.get("conclusion") != "success"]
    if len(rbops_non_ok) >= 2:
        for _r in rbops_non_ok:
            _rid = _r.get("id")
            if not _rid:
                continue
            try:
                _rlog = run(["gh", "run", "view", str(_rid), "-R", "authorss81/rbops", "--log"])
            except Exception:
                _rlog = ""
            if _rlog and re.search(r"REVIEW/FIX ROUND|role: review|cmd_review", _rlog) and re.search(r"quota/rate limit|rate limit|429|exhausted", _rlog, re.I):
                rbops_review_quota_loop.append(_rid)
    if len(rbops_review_quota_loop) >= 2:
        regressions_detected.append(
            f"rbops review->quota->review loop detected in runs {rbops_review_quota_loop} — port .rbops_wip_review state persistence to authorss81/rbops"
        )
    failed_nightlies = []
    for k in ("rb_packages_ops", "rb_apps_ops", "rbos_ops", "rean_ops"):
        nr = next((r for r in runs_map[k]["grouped"].get("Nightly Resumable Ecosystem Sweep", []) if r.get("status") == "completed"), None)
        if nr and nr.get("conclusion") != "success":
            failed_nightlies.append(f"{k}:{nr.get('id')}")
    if failed_nightlies:
        regressions_detected.append(f"nightly sweep failures: {failed_nightlies}")

    rean_active_runs = [
        r.get("id")
        for wf_runs in runs_map.get("rean_ops", {}).get("grouped", {}).values()
        for r in wf_runs
        if r.get("status") in ("in_progress", "queued", "pending", "waiting")
    ]
    if rean_active_runs:
        regressions_detected.append(f"rb-lean/rean-ops is paused/stopped but has active runs: {rean_active_runs}")

    pkg_ext_counts = {
        "rbl": sum(1 for p in pkg_paths if p.startswith("packages/") and p.endswith(".rbl")),
        "redblue": sum(1 for p in pkg_paths if p.startswith("packages/") and p.endswith(".redblue")),
        "rb": sum(1 for p in pkg_paths if p.startswith("packages/") and p.endswith(".rb")),
    }
    app_ext_counts = {
        "rbl": sum(1 for p in app_paths if p.startswith("apps/") and p.endswith(".rbl")),
        "redblue": sum(1 for p in app_paths if p.startswith("apps/") and p.endswith(".redblue")),
        "rb": sum(1 for p in app_paths if p.startswith("apps/") and p.endswith(".rb")),
    }

    rel_info = {"tag": None, "assets": [], "windows_release_binary": False, "windows_fix_verified_on_main": False}
    try:
        r_rel = subprocess.run(
            ["gh", "release", "view", "--repo", "authorss81/redblue", "--json", "tagName,assets,publishedAt"],
            capture_output=True, text=True, timeout=15,
        )
        if r_rel.returncode == 0 and r_rel.stdout.strip():
            rj = json.loads(r_rel.stdout)
            assets = [a.get("name") for a in rj.get("assets", []) if a.get("name")]
            has_win = "rb.exe" in assets
            pub_at = rj.get("publishedAt") or ""
            ci_ok_after = bool(
                rb_ci_latest
                and rb_ci_latest.get("conclusion") == "success"
                and (rb_ci_latest.get("at") or "") > pub_at
            )
            rel_info = {
                "tag": rj.get("tagName"),
                "published_at": pub_at,
                "assets": assets,
                "windows_release_binary": has_win,
                "windows_fix_verified_on_main": ci_ok_after,
            }
            if not has_win and not ci_ok_after:
                regressions_detected.append(f"windows release binary (rb.exe) missing in {rj.get('tagName')}")
            cargo_toml = Path(__file__).resolve().parent.parent / "Cargo.toml"
            if cargo_toml.exists():
                m_ver = re.search(r'(?m)^version\s*=\s*"([^"]+)"', cargo_toml.read_text(encoding="utf-8", errors="ignore"))
                if m_ver and rj.get("tagName") and f"v{m_ver.group(1)}" != rj.get("tagName"):
                    regressions_detected.append(f"release behind Cargo.toml: Cargo.toml=v{m_ver.group(1)} vs latest_release={rj.get('tagName')}")
    except Exception:
        pass

    report = {
        "generated_at": now_iso,
        "delta_since_last_run": delta_info,
        "same_package_concurrent_workers": dup_live_targets,
        "regression_checks": {
            "regression_status": "REGRESSION_DETECTED" if regressions_detected else "OK",
            "regressions_detected": regressions_detected,
            "rbos_makefile": rbos_mk,
            "rbos_gitignore": rbos_gi,
            "empty_pkg_rb_files": empty_pkg_rb,
            "stray_or_weird_files": stray_weird_files,
            "redblue_latest_ci": rb_ci_latest,
            "latest_release": rel_info,
            "failed_nightly_sweeps": failed_nightlies,
            "rbops_review_quota_loop_runs": rbops_review_quota_loop,
        },
        "live_activity": {
            "rb_packages": pkgs_ph.get("active_work", []),
            "rb_apps": apps_ph.get("active_work", []),
            "rbos": rbos_ph.get("active_work", []),
        },
        "failure_details": failure_details,
        "workflow_rotation_quota_check": rot_quota_check,
        "model_incidents": model_incidents,
        "open_prs_and_issues": open_prs_issues,
        "ecosystem_time_wasted": {
            "total_wasted_time": _fmt_secs(total_wasted_secs),
            "total_wasted_secs": total_wasted_secs,
            "total_success_time": _fmt_secs(total_success_secs),
            "overall_waste_pct": round((total_wasted_secs * 100.0) / (total_wasted_secs + total_success_secs), 1)
            if (total_wasted_secs + total_success_secs)
            else 0.0,
            "failed_runs": total_failed,
            "cancelled_runs": total_cancelled,
            "timed_out_runs": total_timed_out,
            "by_repo": {k: v["waste"] for k, v in runs_map.items() if v.get("waste", {}).get("runs_inspected", 0) > 0},
        },
        "org_reinstatement": f_org.result(),
        "redblue": {
            "open_prs": f_rb_prs.result(),
            "workflows": runs_map["redblue"]["grouped"],
        },
        "rbops": {
            "done_count": len(rbops_done),
            "last_done": rbops_done[-5:],
            "blocked": rbops_blk,
            "workflows": runs_map["rbops"]["grouped"],
        },
        "rb_packages": {
            "dir_count": len(pkgs),
            "extension_counts": pkg_ext_counts,
            "v1_gate_10k_pct": round(len(pkgs) * 100.0 / 10000.0, 2),
            "commits_24h": f_pkgs_c24.result(),
            "open_prs": f_pkgs_prs.result(),
            "domain_breakdown": _domain_breakdown(pkgs),
            "similar_package_pairs": _detect_similar_names(pkgs),
            "all_packages": pkgs if len(pkgs) < 200 else f"<omitted: {len(pkgs)} packages (>= 200); see new_packages & domain_breakdown>",
            "rb_pkg_indexed": len(indexed_pkg_names),
            "unindexed_packages": unindexed_pkgs,
            "active_leases": sorted([p for p in rbpkg_f if p.startswith("leases/") and p.endswith(".json")]),
            "phases": pkgs_ph,
            "phase_timings": f_pkg_timings.result(),
            "workflows": runs_map["rb_packages_ops"]["grouped"],
            "random_inspect": _sample_packages(pkgs, pkg_slice_map, 3),
        },
        "rb_apps": {
            "dir_count": len(apps),
            "extension_counts": app_ext_counts,
            "commits_24h": f_apps_c24.result(),
            "open_prs": f_apps_prs.result(),
            "similar_app_pairs": _detect_similar_names(apps),
            "all_apps": apps if len(apps) < 200 else f"<omitted: {len(apps)} apps (>= 200); see new_apps>",
            "phases": apps_ph,
            "phase_timings": f_app_timings.result(),
            "workflows": runs_map["rb_apps_ops"]["grouped"],
            "random_inspect": _sample_apps(apps, app_paths, app_slice_map, 2),
        },
        "rbos": {
            "file_count": len(rbos_f),
            "subsystems": rbos_subsystems,
            "commits_24h": f_rbos_c24.result(),
            "phases": rbos_ph,
            "workflows": runs_map["rbos_ops"]["grouped"],
        },
        "rean": {
            "lean_proofs": rean_lean,
            "phases": rean_ph,
            "workflows": runs_map["rean_ops"]["grouped"],
        },
        "rb_ide": {
            "workflows": runs_map["rb_ide_ops"]["grouped"],
        },
        "rbl_gui": {
            "component_count": gui_components_cnt,
            "commits_24h": f_gui_c24.result(),
            "phases": gui_ph,
            "workflows": runs_map["rbl_gui_ops"]["grouped"],
        },
        "rbl_ide": {
            "file_count": len(ide2_t),
            "commits_24h": f_ide2_c24.result(),
            "phases": ide2_ph,
            "workflows": runs_map.get("rbl-ide/ops", {}).get("grouped", {}),
        },
        "rbl_os": {
            "file_count": len(os2_t),
            "commits_24h": f_os2_c24.result(),
            "phases": os2_ph,
            "workflows": runs_map.get("rbl-os/ops", {}).get("grouped", {}),
        },
        "last_10_workflow_runs_by_repo": {
            repo_slugs.get(k, k): v.get("last_10_runs", [])
            for k, v in runs_map.items()
            if v.get("last_10_runs")
        },
    }
    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
