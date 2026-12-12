#!/usr/bin/env python3
import ast
import io
import sys
import tokenize
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SKIP = {".git", "target", "__pycache__", ".venv", "node_modules"}


def ident_before(text, index):
    return index > 0 and (text[index - 1].isalnum() or text[index - 1] == "_")


def skip_cooked(text, index):
    limit = len(text)
    cursor = index + 1
    while cursor < limit:
        if text[cursor] == "\n":
            return cursor
        if text[cursor] == "\\":
            cursor += 2
            continue
        if text[cursor] == '"':
            return cursor + 1
        cursor += 1
    return limit


def skip_tick(text, index):
    limit = len(text)
    cursor = index + 1
    if cursor >= limit:
        return limit
    if text[cursor] == "\\":
        cursor += 1
        if cursor >= limit:
            return limit
        if text[cursor] == "u" and cursor + 1 < limit and text[cursor + 1] == "{":
            cursor += 2
            while cursor < limit and text[cursor] != "}":
                cursor += 1
            cursor = min(cursor + 1, limit)
        elif text[cursor] == "x":
            cursor = min(cursor + 3, limit)
        else:
            cursor += 1
        if cursor < limit and text[cursor] == "'":
            return cursor + 1
        return index + 1
    if cursor + 1 < limit and text[cursor] != "\n" and text[cursor + 1] == "'":
        return cursor + 2
    if text[cursor].isalpha() or text[cursor] == "_":
        cursor += 1
        while cursor < limit and (text[cursor].isalnum() or text[cursor] == "_"):
            cursor += 1
        return cursor
    return index + 1


def skip_prefixed(text, index):
    limit = len(text)
    cursor = index
    if text[cursor] in "bc" and cursor + 1 < limit and text[cursor + 1] in "\"'r":
        cursor += 1
    if cursor >= limit or text[cursor] != "r":
        if cursor != index and cursor < limit and text[cursor] == '"':
            return skip_cooked(text, cursor)
        if cursor != index and cursor < limit and text[cursor] == "'":
            return skip_tick(text, cursor)
        return None
    end_at = cursor + 1
    hashes = 0
    while end_at < limit and text[end_at] == "#":
        hashes += 1
        end_at += 1
    if end_at >= limit or text[end_at] != '"':
        return None
    closing = '"' + ("#" * hashes)
    end_at += 1
    while end_at < limit and not text.startswith(closing, end_at):
        end_at += 1
    if text.startswith(closing, end_at):
        return end_at + len(closing)
    return limit


def skip_rust_literal(text, index):
    char = text[index]
    if char == '"':
        return skip_cooked(text, index)
    if char == "'":
        return skip_tick(text, index)
    if char in "bcr" and not ident_before(text, index):
        return skip_prefixed(text, index)
    return None


def rust_comment_lines(text):
    found = []
    index = 0
    limit = len(text)
    line = 1
    while index < limit:
        char = text[index]
        if char == "\n":
            line += 1
            index += 1
            continue
        if char == "/" and index + 1 < limit and text[index + 1] == "/":
            found.append(line)
            while index < limit and text[index] != "\n":
                index += 1
            continue
        if char == "/" and index + 1 < limit and text[index + 1] == "*":
            found.append(line)
            index += 2
            depth = 1
            while index < limit and depth:
                if text[index] == "\n":
                    line += 1
                    index += 1
                    continue
                if text[index] == "/" and index + 1 < limit and text[index + 1] == "*":
                    depth += 1
                    index += 2
                    continue
                if text[index] == "*" and index + 1 < limit and text[index + 1] == "/":
                    depth -= 1
                    index += 2
                    continue
                index += 1
            continue
        nxt = skip_rust_literal(text, index)
        if nxt is not None and nxt > index:
            line += text.count("\n", index, nxt)
            index = nxt
            continue
        index += 1
    return found


def python_findings(source):
    found = []
    try:
        tree = ast.parse(source)
    except SyntaxError as err:
        found.append((err.lineno or 1, "no se pudo parsear"))
        tree = None
    if tree is not None:
        for node in ast.walk(tree):
            value = getattr(node, "value", None)
            if (
                isinstance(node, ast.Expr)
                and isinstance(value, ast.Constant)
                and isinstance(value.value, str)
            ):
                found.append((node.lineno, "comentario"))
    try:
        tokens = tokenize.tokenize(io.BytesIO(source.encode()).readline)
        for token in tokens:
            if token.type != tokenize.COMMENT:
                continue
            if token.start[0] == 1 and token.string.startswith("#!"):
                continue
            found.append((token.start[0], "comentario"))
    except tokenize.TokenError:
        found.append((1, "no se pudo tokenizar"))
    unique = []
    seen = set()
    for item in found:
        if item not in seen:
            seen.add(item)
            unique.append(item)
    return unique


def dockerfile_comment_lines(text):
    return [
        number
        for number, line in enumerate(text.splitlines(), 1)
        if line.lstrip().startswith("#")
    ]


def tracked_files():
    files = []
    for path in ROOT.rglob("*"):
        if not path.is_file():
            continue
        if any(part in SKIP for part in path.parts):
            continue
        if path.suffix in {".py", ".rs"} or path.name == "Dockerfile":
            files.append(path)
    return sorted(files)


def scan():
    findings = []
    for path in tracked_files():
        text = path.read_text(encoding="utf-8")
        relative = path.relative_to(ROOT).as_posix()
        if path.suffix == ".rs":
            for line in rust_comment_lines(text):
                findings.append(f"{relative}:{line}: comentario")
        elif path.suffix == ".py":
            for line, kind in python_findings(text):
                findings.append(f"{relative}:{line}: {kind}")
        elif path.name == "Dockerfile":
            for line in dockerfile_comment_lines(text):
                findings.append(f"{relative}:{line}: comentario")
    return findings


def self_test():
    assert rust_comment_lines("let x = 1;\n") == []
    assert rust_comment_lines("#[tokio::main]\nfn main() {}\n") == []
    assert rust_comment_lines("fn f<'a>(x: &'a str) -> &'a str { x }\n") == []
    assert rust_comment_lines("if line.starts_with('#') {}\n") == []
    assert rust_comment_lines('"// no"\n') == []
    assert rust_comment_lines('r#"\n// no\n"#\nlet t = 1;\n') == []
    assert rust_comment_lines("let x = 1; // no\n") == [1]
    assert rust_comment_lines("let a = 1;\n// hi\n") == [2]
    assert rust_comment_lines("/* outer\n/* inner */\nstill */\nlet a = 1;\n") == [1]
    assert rust_comment_lines('out.push_str("\\\\");\n') == []
    assert rust_comment_lines("'\\\\' => out.push_str(\"\\\\\"),\n") == []
    assert python_findings("#!/usr/bin/env python3\nx = \"#\"\n") == []
    assert python_findings("#!/usr/bin/env python3\n# hola\n") == [(2, "comentario")]
    assert python_findings('"""doc"""\n') == [(1, "comentario")]
    assert python_findings('def f():\n    """doc"""\n    return 1\n') == [(2, "comentario")]
    assert dockerfile_comment_lines("FROM debian\n") == []
    assert dockerfile_comment_lines("# build\nFROM debian\n") == [1]
    repo = scan()
    assert repo == [], repo


if __name__ == "__main__":
    if "--self-test" in sys.argv:
        self_test()
        raise SystemExit(0)
    found = scan()
    if found:
        sys.stdout.write("\n".join(found) + "\n")
        raise SystemExit(1)
