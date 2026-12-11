"""#1227: the closure-source edits, as anchored replacements (shared by the differential and the builder)."""


def once(text, old, new):
    if text.count(old) != 1:
        raise SystemExit(f"anchor count {text.count(old)} != 1: {old[:70]!r}")
    return text.replace(old, new)


LIFT = r'''def _lift_substitutions(cmd: str) -> str:
    """Rewrite QUOTED command substitutions into the unquoted `$( … )` spelling (#1227).

    `echo "$(touch F)"` and `` echo `touch F` `` run `touch F` exactly as `echo $(touch F)`
    does, but only the last is visible to the walker: `(` and `)` are separators, so the
    inner command becomes a segment of its own. Inside double quotes, and in either backtick
    form, the whole substitution stays glued in one word and its write is never resolved.
    This returns the command with each such substitution lifted out: the double quote is
    closed before it and reopened after it, and a backtick pair becomes `$( … )`.

    THIS IS A SECOND QUOTE WALK, AND `_tokenize` SAYS THERE MUST BE ONLY ONE. The rule it
    protects is that two models must never DECIDE one command between them. They do not: the
    command as written is still tokenized and walked by shlex alone, exactly as before, and
    the lifted text is walked IN ADDITION, its targets unioned in (`_bash_write_targets`).
    Where this walk misreads a quote it can only add a target or an out-of-grammar signal,
    or miss a substitution that was already missed; it cannot remove anything the first walk
    found. A command with nothing to lift is returned unchanged and walked once.

    What is lifted: `$( … )` inside double quotes, backticks anywhere outside single quotes,
    and both inside the body of a heredoc whose delimiter is unquoted (bash expands those).
    What is not: `$(( … ))` arithmetic is left quoted, though a substitution inside it is
    still lifted; single-quoted text and `$'…'` are literal and skipped; a heredoc DELIMITER
    word is never expanded by Bash and is copied as written.
    """
    out = []
    n = len(cmd)

    def backtick(i):
        """`i` is just past an opening backtick. Returns (body, index past the closer)."""
        buf = []
        while i < n and cmd[i] != "`":
            if cmd[i] == "\\" and i + 1 < n and cmd[i + 1] in "`\\$":
                buf.append(cmd[i + 1])
                i += 2
                continue
            buf.append(cmd[i])
            i += 1
        return "".join(buf), i + 1

    def paren(i):
        """`i` is just past `$(`. Returns (body, index past the matching `)`), or None."""
        depth, j, at_word = 1, i, True
        while j < n:
            ch = cmd[j]
            if ch == "#" and at_word:
                k = cmd.find("\n", j)
                if k < 0:
                    return None
                j = k
                continue
            at_word = ch in " \t\n;|&(){}"
            if ch == "\\":
                j += 2
                continue
            if ch == "'":
                k = cmd.find("'", j + 1)
                if k < 0:
                    return None
                j = k + 1
                continue
            if ch == '"':
                j += 1
                while j < n and cmd[j] != '"':
                    if cmd[j] == "\\":
                        j += 1
                    elif cmd.startswith("$(", j):
                        inner = paren(j + 2)
                        if inner is None:
                            return None
                        j = inner[1] - 1
                    j += 1
                j += 1
                continue
            if ch == "`":
                j = backtick(j + 1)[1]
                continue
            if ch == "(":
                depth += 1
            elif ch == ")":
                depth -= 1
                if depth == 0:
                    return cmd[i:j], j + 1
            j += 1
        return None

    def quoted(i, closer):
        """Copy double-quoted text (or, with closer None, an expanding heredoc body) from `i`,
        lifting what it holds. Returns the index of the closing quote, or `n`."""
        while i < n and cmd[i] != closer:
            ch = cmd[i]
            if ch == "\\" and i + 1 < n:
                out.append(cmd[i:i + 2])
                i += 2
                continue
            if ch == "`":
                body, i = backtick(i + 1)
                out.append('"$(' + _lift_substitutions(body) + ')"')
                continue
            if cmd.startswith("$(", i) and not cmd.startswith("$((", i):
                found = paren(i + 2)
                if found is not None:
                    out.append('"$(' + _lift_substitutions(found[0]) + ')"')
                    i = found[1]
                    continue
            out.append(ch)
            i += 1
        return i

    i = 0
    word_start = True       # a `#` here opens a comment
    while i < n:
        ch = cmd[i]
        if ch == "\\" and i + 1 < n:
            out.append(cmd[i:i + 2])
            i += 2
            word_start = False
            continue
        if ch == "#" and word_start:
            k = cmd.find("\n", i)
            k = n if k < 0 else k
            out.append(cmd[i:k])
            i = k
            continue
        if ch == "'" or (ch == "$" and cmd.startswith("$'", i)):
            j = i + (2 if ch == "$" else 1)
            while j < n and cmd[j] != "'":
                j += 2 if (ch == "$" and cmd[j] == "\\") else 1
            out.append(cmd[i:j + 1])
            i = j + 1
            word_start = False
            continue
        if ch == '"':
            out.append('"')
            i = quoted(i + 1, '"')
            if i < n:
                out.append('"')
            i += 1
            word_start = False
            continue
        if ch == "`":
            body, i = backtick(i + 1)
            out.append("$(" + _lift_substitutions(body) + ")")
            word_start = False
            continue
        if ch == "<" and cmd.startswith("<<", i) and not cmd.startswith("<<<", i):
            m = _HEREDOC_OP.match(cmd, i)
            eol = cmd.find("\n", i)
            if m and eol >= 0:
                # The rest of the operator line is code and is scanned as such; the body is
                # copied as written, and when the delimiter is unquoted the substitutions in it
                # are also appended after the terminator, as commands of their own.
                expands, delim = not m.group(1), m.group(2)
                lines = cmd[eol + 1:].split("\n")
                end = next((k for k, ln in enumerate(lines) if ln.strip() == delim), None)
                if end is not None:
                    body = "\n".join(lines[:end])
                    head = _lift_substitutions(cmd[m.end():eol])
                    tail_at = eol + 1 + len(body) + 1 + len(lines[end])
                    out.append(cmd[i:m.end()] + head + "\n" + body + "\n" + lines[end])
                    if expands:
                        mark = len(out)
                        save_cmd, save_n = cmd, n
                        cmd, n = body + "\n", len(body) + 1
                        quoted(0, None)
                        cmd, n = save_cmd, save_n
                        lifted = [p for p in out[mark:] if p.startswith('"$(')]
                        del out[mark:]
                        for p in lifted:
                            out.append("\n" + p[1:-1])
                    i = tail_at
                    word_start = True
                    continue
            # Any other delimiter word (`<<"$(x)"`, `<<\\EOF`): Bash expands nothing in a heredoc
            # delimiter, so the word is copied as written, never lifted.
            j = i + 2 + (1 if cmd.startswith("<<-", i) else 0)
            while j < n and cmd[j] in " \t":
                j += 1
            while j < n and cmd[j] not in " \t\n;|&()<>":
                if cmd[j] == "\\":
                    j += 2
                elif cmd[j] in "'\"":
                    k = cmd.find(cmd[j], j + 1)
                    j = n if k < 0 else k + 1
                else:
                    j += 1
            out.append(cmd[i:j])
            i = j
            word_start = False
            continue
        out.append(ch)
        word_start = ch in " \t\n;|&(){}"
        i += 1
    return "".join(out)


'''


def patch_closure(src):
    # 1. The walk keeps its body under a new name; the public name unions it with the lifted walk.
    src = once(src, '''def _bash_write_targets(command: str) -> list:
    """All write-position arguments across a compound command: redirect targets plus each
    simple command's write positions, each resolved against the cd-tracked effective cwd.
    Raises on tokenizer failure (caller -> unparseable posture) and raises _OutOfGrammar on
    any out-of-grammar construct (caller -> out-of-grammar posture)."""
    toks = _tokenize(_strip_heredoc_bodies(command))
''', LIFT + '''def _bash_write_targets(command: str) -> list:
    """All write-position arguments across a compound command: redirect targets plus each
    simple command's write positions, each resolved against the cd-tracked effective cwd.
    Raises on tokenizer failure (caller -> unparseable posture) and raises _OutOfGrammar on
    any out-of-grammar construct (caller -> out-of-grammar posture).

    The command is walked as written, and when it holds a quoted substitution it is walked a
    second time with those lifted into view (#1227). The two walks are UNIONED: the second
    can add targets or an out-of-grammar signal and can take nothing away."""
    try:
        lifted = _lift_substitutions(command)
    except Exception:  # noqa: BLE001 - the lift is additive; failing to lift is the old behaviour
        lifted = command
    if lifted == command:
        return _walk_write_targets(command)
    targets, oog = [], False
    for text, is_lift in ((command, False), (lifted, True)):
        try:
            got = _walk_write_targets(text)
        except _OpaqueWriter:
            raise
        except _OutOfGrammar:
            oog = True
            continue
        except Exception:
            if not is_lift:
                raise
            oog = True      # only the rewrite failed to parse: undecidable, not unparseable
            continue
        targets.extend(t for t in got if t not in targets)
    if oog:
        raise _OutOfGrammar()
    return targets


def _walk_write_targets(command: str) -> list:
    """One walk of one command text. See `_bash_write_targets`."""
    toks = _tokenize(_strip_heredoc_bodies(command))
''')
    # 2. `<( … )`: the `(` after `<` opens a command, it is not the redirect's operand.
    src = once(src, '''            if t in ("<", "<<", "<<<", "<<-"):
                if t == "<" and i + 1 < len(toks) and not _is_punct(toks[i + 1]):
                    stdin_src = toks[i + 1]  # patch/git-apply may consume this as input
                i += 2  # read redirect / heredoc delimiter — source side, skip operand
                continue
''', '''            if t in ("<", "<<", "<<<", "<<-"):
                if t == "<" and i + 1 < len(toks) and toks[i + 1] == "(":
                    # `<( … )` process substitution (#1227): the `(` is not an operand to
                    # skip. Left in place it is a separator, and the inner command is walked.
                    i += 1
                    continue
                if t == "<" and i + 1 < len(toks) and not _is_punct(toks[i + 1]):
                    stdin_src = toks[i + 1]  # patch/git-apply may consume this as input
                i += 2  # read redirect / heredoc delimiter — source side, skip operand
                continue
''')
    # 3. The out-of-grammar vocabulary scan also reads the lifted text, so a closure path inside
    #    a quoted substitution is vocabulary.
    src = once(src, '''    try:
        toks = _tokenize(command)
    except Exception:
        return command.split()
    out = [t for t in toks if not _is_punct(t)]
''', '''    try:
        toks = _tokenize(command)
    except Exception:
        return command.split()
    try:
        lifted = _lift_substitutions(command)
    except Exception:  # noqa: BLE001 - additive: without the lift this is the old scan
        lifted = command
    if lifted != command:
        try:
            toks = toks + ["\\n"] + _tokenize(lifted)
        except Exception:  # noqa: BLE001
            # The lifted text does not tokenize (a comment's stray quote inside the body, for
            # one). Its words are still vocabulary: split on whitespace rather than lose them.
            toks = toks + ["\\n"] + lifted.split()
    out = [t for t in toks if not _is_punct(t)]
''')
    return src
