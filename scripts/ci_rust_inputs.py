"""Find committed Rust sources that consume otherwise documentation-only paths."""
from pathlib import Path, PurePosixPath
import posixpath
import re
import subprocess
import sys


LITERAL = r'r(?P<hash>#{0,255})"(?P<raw>.*?)"(?P=hash)|"(?P<quoted>(?:[^"\\]|\\.)*)"'
STRING = re.compile(LITERAL, re.S)
SPACE = r'(?:\s|//[^\n]*|/\*.*?\*/)*'
OPEN = r'[({\[]'
CLOSE = r'[)}\]]'
ITEM = re.compile(r"//[^\n]*|/\*|'(?:[^'\\\n]|\\.)'|" +
                  rf'(?P<include>\binclude_(?:str|bytes){SPACE}!{SPACE}{OPEN})|{LITERAL}', re.S)
BLOCK = re.compile(r'/\*|\*/')
GAP = re.compile(SPACE, re.S)
CONCAT = re.compile(rf'concat{SPACE}!{SPACE}{OPEN}{SPACE}', re.S)
MANIFEST = re.compile(rf'env{SPACE}!{SPACE}{OPEN}{SPACE}"CARGO_MANIFEST_DIR"{SPACE},?{SPACE}{CLOSE}{SPACE},{SPACE}', re.S)
SEPARATOR = re.compile(rf'{SPACE},{SPACE}', re.S)
END = re.compile(rf'{SPACE},?{SPACE}{CLOSE}', re.S)
ESCAPE = re.compile(r'\\(?:x([0-9a-fA-F]{2})|u\{([0-9a-fA-F_]+)\}|(\n\s*)|(.))', re.S)


def literal(match):
    if match['raw'] is not None:
        return match['raw']

    def unescape(escape):
        if escape[1] or escape[2]:
            return chr(int(escape[1] or escape[2], 16))
        return '' if escape[3] else {'n': '\n', 'r': '\r', 't': '\t', '0': '\0'}.get(escape[4], escape[4])

    return ESCAPE.sub(unescape, match['quoted'])


def include_path(text, offset, directory, manifest):
    offset = GAP.match(text, offset).end()
    concat = CONCAT.match(text, offset)
    parts = []
    from_manifest = False
    if concat:
        offset = concat.end()
        env = MANIFEST.match(text, offset)
        if env:
            offset = env.end()
            from_manifest = True
    while (item := STRING.match(text, offset)) is not None:
        parts.append(literal(item))
        offset = item.end()
        separator = SEPARATOR.match(text, offset) if concat else None
        if not separator or not STRING.match(text, separator.end()):
            break
        offset = separator.end()
    end = END.match(text, offset)
    if not parts or not end or (concat and not END.match(text, end.end())):
        return None
    path = ''.join(parts)
    if from_manifest:
        return repo_path('', (manifest or '.') + path)
    return repo_path(directory, path)


def repo_path(directory, path):
    path = posixpath.normpath(posixpath.join(directory, path))
    if path == '..' or path.startswith(('/', '../')):
        return None
    return '' if path == '.' else path


def consumes(text, source, manifest, candidates):
    directory = posixpath.dirname(source)
    build_script = posixpath.basename(source) == 'build.rs'
    offset = 0
    while (item := ITEM.search(text, offset)) is not None:
        offset = item.end()
        if item[0] == '/*':
            depth = 1
            while depth and (marker := BLOCK.search(text, offset)) is not None:
                offset = marker.end()
                depth += 1 if marker[0] == '/*' else -1
            if depth:
                raise ValueError(f'unterminated Rust comment in {source}')
        elif item['include'] is not None:
            if include_path(text, offset, directory, manifest) in candidates:
                return True
        elif build_script and (item['raw'] is not None or item['quoted'] is not None):
            path = literal(item)
            watch = re.fullmatch(r'cargo:{1,2}rerun-if-changed=(.+)', path)
            if watch:
                path = repo_path(manifest, watch[1])
                if path is not None and (not path or any(candidate == path or candidate.startswith(path + '/') for candidate in candidates)):
                    return True
            elif repo_path(manifest, path) in candidates:
                return True
    return False


def referenced_sources(root, revision, candidates, *, first_only=False):
    """Read the requested tree, including sources of references to deleted inputs."""
    candidates = set(candidates)
    if not candidates:
        return set()

    def git(*args, **options):
        return subprocess.check_output(['git', *args], cwd=root, **options)

    revision = git('rev-parse', '--verify', f'{revision}^{{commit}}').decode().strip()
    names = git('ls-tree', '--full-tree', '-rz', '--name-only', revision).decode().split('\0')
    manifests = {posixpath.dirname(name) for name in names if posixpath.basename(name) == 'Cargo.toml'}
    sources = {name for name in names if posixpath.basename(name) == 'build.rs'}
    matches = subprocess.run(['git', 'grep', '--full-name', '-lz', '-E', 'include_(str|bytes)', revision, '--', '*.rs'],
                             cwd=root, stdout=subprocess.PIPE)
    if matches.returncode not in (0, 1):
        matches.check_returncode()
    sources.update(ref.split(':', 1)[1] for ref in matches.stdout.decode().split('\0') if ref)
    # One reader for every source: a process per file made this scan take
    # seconds, and the merge gate waits on it.
    ordered = sorted(sources)
    blobs = git('cat-file', '--batch', input=''.join(f'{revision}:{source}\n' for source in ordered).encode())
    hits = set()
    offset = 0
    for source in ordered:
        header_end = blobs.index(b'\n', offset)
        _, kind, size = blobs[offset:header_end].rsplit(b' ', 2)
        if kind != b'blob':
            raise ValueError(f'cannot read {source} at {revision}')
        start = header_end + 1
        offset = start + int(size) + 1
        text = blobs[start:offset - 1].decode()
        manifest = next((str(parent) for parent in PurePosixPath(source).parents if str(parent) in manifests), '')
        if consumes(text, source, manifest, candidates):
            hits.add(source)
            if first_only:
                break
    return hits


if __name__ == '__main__':
    hits = referenced_sources(Path.cwd(), sys.argv[1], sys.stdin.read().splitlines(), first_only=True)
    print('rust-touched' if hits else 'docs-only')
