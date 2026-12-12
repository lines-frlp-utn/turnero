#!/usr/bin/env python3
import json
import os
import re
import subprocess
import sys
from pathlib import Path

TYPES = "feat|fix|docs|style|refactor|perf|test|build|ci|chore|revert"
SUBJECT = re.compile(
    rf"^(?:{TYPES})(?:\([a-z0-9][a-z0-9._/-]*\))?!?: (?P<desc>\S(?:.*\S)?)$"
)
LIMIT = 100


def problem(message, allow_merge=False):
    lines = message.replace("\r\n", "\n").replace("\r", "\n").split("\n")
    if lines and lines[-1] == "":
        lines.pop()
    if not lines or lines[0].strip() == "":
        return "el mensaje está vacío"
    subject = lines[0]
    if allow_merge and subject.startswith("Merge "):
        return None
    if len(subject) > LIMIT:
        return f"el asunto supera los {LIMIT} caracteres"
    match = SUBJECT.match(subject)
    if match is None:
        return "el asunto tiene que ser tipo(alcance): descripción"
    if match.group("desc").endswith("."):
        return "el asunto termina en punto"
    if len(lines) > 1 and lines[1] != "":
        return "falta una línea en blanco entre el asunto y el cuerpo"
    return None


def git_messages(rev_range):
    result = subprocess.run(
        ["git", "log", "--reverse", f"--format=%H%n%B%x00", rev_range],
        text=True,
        errors="replace",
        capture_output=True,
        check=False,
    )
    if result.returncode != 0:
        sys.stderr.write(result.stderr)
        raise SystemExit(result.returncode)
    found = []
    for record in result.stdout.split("\0"):
        record = record.strip("\n")
        if not record.strip():
            continue
        sha, _, body = record.partition("\n")
        found.append((sha, body))
    return found


def sha_exists(sha):
    result = subprocess.run(
        ["git", "cat-file", "-e", f"{sha}^{{commit}}"],
        capture_output=True,
        check=False,
    )
    return result.returncode == 0


def check_range(rev_range, allow_merge):
    errors = []
    for sha, body in git_messages(rev_range):
        err = problem(body, allow_merge=allow_merge)
        if err:
            subject = body.split("\n", 1)[0]
            errors.append(f"{sha[:7]}: {err}: {subject}")
    return errors


def check_event_payload():
    path = os.environ.get("GITHUB_EVENT_PATH", "")
    if not path:
        return ["no encontré los commits del push"]
    event = json.loads(Path(path).read_text(encoding="utf-8"))
    errors = []
    for commit in event.get("commits") or []:
        message = commit.get("message") or ""
        err = problem(message, allow_merge=True)
        if err:
            sha = (commit.get("id") or "")[:7]
            subject = message.split("\n", 1)[0]
            errors.append(f"{sha}: {err}: {subject}")
    return errors


def check_title(title):
    err = problem(title, allow_merge=False)
    if err:
        return [f"pr: {err}: {title}"]
    return []


def collect():
    event = os.environ.get("EVENT_NAME", "")
    if event == "pull_request":
        base = os.environ["BASE_SHA"]
        errors = check_range(f"{base}..HEAD", allow_merge=True)
        errors.extend(check_title(os.environ.get("PR_TITLE", "")))
        return errors
    if event == "push":
        before = os.environ.get("BEFORE_SHA", "")
        if before and set(before) != {"0"} and sha_exists(before):
            return check_range(f"{before}..HEAD", allow_merge=True)
        return check_event_payload()
    return check_range("origin/main..HEAD", allow_merge=True)


def self_test():
    assert problem("feat: agrega el bot") is None
    assert problem("feat(bot): agrega el bot") is None
    assert problem("feat!: agrega el bot") is None
    assert problem("feat(bot)!: agrega el bot") is None
    assert problem("docs(readme): explica el pipeline") is None
    assert problem("ci: agrega el workflow") is None
    assert problem("feat: transcripción") is None
    assert problem("feat: agrega\n\ncuerpo\n") is None
    assert problem("revert: feat: algo") is None
    assert problem("Merge pull request #1 from lines/transcription", allow_merge=True) is None
    assert problem("Feat: agrega") is not None
    assert problem("feat: agrega.") is not None
    assert problem("agrega el bot") is not None
    assert problem("feat:agrega") is not None
    assert problem("feat: ") is not None
    assert problem("feat(): agrega") is not None
    assert problem("feat: agrega\ncuerpo") is not None
    assert problem("Merge pull request #1", allow_merge=False) is not None
    assert problem("feat: " + ("a" * 95)) is not None
    assert problem("fix: a") is None


if __name__ == "__main__":
    if "--self-test" in sys.argv:
        self_test()
        raise SystemExit(0)
    found = collect()
    if found:
        sys.stdout.write("\n".join(found) + "\n")
        raise SystemExit(1)
