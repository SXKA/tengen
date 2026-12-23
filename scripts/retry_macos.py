"""Retry a single hosted macOS job only when GitHub confirms a shortage."""

import json
import os
from pathlib import Path
import subprocess
import time


MAC = "Engine (macos-latest)"
BENCH = "Same bench on every platform"
NOT_ACQUIRED = "The job was not acquired by Runner of type hosted even after multiple attempts"
CAPACITY = "Due to capacity constraints, jobs targeting macOS arm64 runners may experience longer queue times."
DELAYS = (60, 120, 240)


def api(path, method="GET"):
    endpoint = f"repos/{os.environ['GITHUB_REPOSITORY']}/{path}"
    data = subprocess.check_output(["gh", "api", "--method", method, endpoint])
    return json.loads(data) if data.strip() else None


def current(run, repo):
    if (run["path"] != ".github/workflows/ci.yml" or run["status"] != "completed"
            or run["conclusion"] not in ("failure", "cancelled")
            or (run.get("head_repository") or {}).get("full_name") != repo):
        return False
    if run["event"] == "push":
        return (run["head_branch"] == "master"
                and api("git/ref/heads/master")["object"]["sha"] == run["head_sha"])
    if run["event"] != "pull_request" or len(run["pull_requests"]) != 1:
        return False
    pr = api(f"pulls/{int(run['pull_requests'][0]['number'])}")
    return (pr["state"] == "open" and pr["base"]["ref"] == "master"
            and (pr["head"]["repo"] or {}).get("full_name") == repo
            and pr["head"]["sha"] == run["head_sha"] and pr["head"]["ref"] == run["head_branch"])


def candidate(run_id, attempt):
    response = api(f"actions/runs/{run_id}/attempts/{attempt}/jobs?per_page=100")
    jobs = response["jobs"]
    if response["total_count"] != len(jobs):
        return None
    mac = [job for job in jobs if job["name"] == MAC]
    if len(mac) != 1:
        return None
    job = mac[0]
    if (job["status"] != "completed" or job["conclusion"] != "cancelled"
            or job.get("steps") != [] or job.get("runner_id") != 0
            or job["labels"] != ["macos-latest"] or job["run_attempt"] != attempt):
        return None
    for other in jobs:
        if other == job or other["conclusion"] == "success":
            continue
        if other["name"] != BENCH or other["conclusion"] != "skipped":
            return None

    job_id = int(job["id"])
    notes = api(f"check-runs/{job_id}/annotations?per_page=100")
    failures = [a["message"] for a in notes if a["annotation_level"] == "failure"]
    if failures == [NOT_ACQUIRED] and any(
            a["annotation_level"] == "notice" and a["message"] == CAPACITY for a in notes):
        return job_id
    return None


def retry(event, repo):
    run_id, attempt = int(event["id"]), int(event["run_attempt"])
    if not 1 <= attempt <= len(DELAYS):
        return
    path = f"actions/runs/{run_id}"
    run = api(path)
    if run["run_attempt"] != attempt or run["head_sha"] != event["head_sha"] or not current(run, repo):
        return
    job_id = candidate(run_id, attempt)
    if job_id is None:
        return
    delay = DELAYS[attempt - 1]
    print(f"Hosted macOS shortage for job {job_id}. Rechecking in {delay} seconds.", flush=True)
    time.sleep(delay)
    latest = api(path)
    if (latest["run_attempt"] == attempt and latest["head_sha"] == run["head_sha"]
            and current(latest, repo) and candidate(run_id, attempt) == job_id):
        # GitHub includes dependent jobs when rerunning this specific job.
        api(f"actions/jobs/{job_id}/rerun", "POST")
        print(f"Requested retry {attempt} of {len(DELAYS)} for job {job_id}.")


if __name__ == "__main__":
    event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())
    retry(event["workflow_run"], os.environ["GITHUB_REPOSITORY"])
