#!/usr/bin/env python3
"""Resolve a project's brand for a Cassy deliverable: tokens, type and mark.

`cas deliverable brand` materializes this script beside the bundled default
tokens and runs it; it prints one JSON document {receipt, css, mark_uri}.
Brand code lives only here: renderers emit the `/*cas:brand*/` style marker
and `<!--cas:brand-mark-->` lockup marker, and the CLI fills them.

Order for document deliverables: the target repo's root `brand-guide/` (or an
explicit `--brand-guide <dir>` suite paired with `--root <target>`) first
(`brand-guide/README.md` for document rules, `brand-guide/DESIGN.md` if present
for document-specific design in the existing DESIGN.md format), then
`docs/deliverables/PROFILE.md`, `docs/sow/DELIVERY.md`, the DESIGN.md nearest
`--surface`, the root `DESIGN.md`, or a single nested `DESIGN.md` such as
`apps/frontend/DESIGN.md`. `inherits:` naming another DESIGN.md is followed.
Within that chain the CSS `source` + `maps` path wins (layered with explicit
value overrides from nearer files); refused or absent CSS falls to design-spec
value keys (`colors`, `typography`, `rounded`).

When a guide wins, differing `docs/deliverables/PROFILE.md` or
`docs/sow/DELIVERY.md` design references warn (document and UI design may
differ). Explicit `--tokens` remains supported outside guide-managed reports,
never silently overriding a guide (refused for customer guide-managed runs,
warned for internal). Genuinely invalid or unresolved branding refuses customer
output and never emits bundled Petrastella defaults; internal deliverables may
fall back to `design-tokens.json` or bundled defaults.
"""
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys

FACE_BYTES = 400_000
MARK_TYPES = {'.svg': 'image/svg+xml', '.png': 'image/png', '.jpg': 'image/jpeg',
              '.jpeg': 'image/jpeg', '.webp': 'image/webp'}
GENERIC_FAMILIES = {'serif', 'sans-serif', 'monospace', 'cursive', 'fantasy', 'system-ui',
                    'ui-serif', 'ui-sans-serif', 'ui-monospace', 'ui-rounded', 'math'}
FALLBACK_STACK = {'display': ['ui-sans-serif', 'system-ui', 'sans-serif'],
                  'body': ['ui-sans-serif', 'system-ui', 'sans-serif'],
                  'mono': ['ui-monospace', 'SFMono-Regular', 'Menlo', 'Consolas', 'monospace']}
# design-spec role names a project may use where the report templates read
# Petrastella roles; each missing report role takes the first project role named.
ROLE_ALIASES = {
    'ink': ('text',), 'ink-muted': ('text-muted', 'ink-secondary'), 'line': ('border',),
    'line-strong': ('border-strong', 'line', 'border'), 'good': ('success',),
    'verdict': ('accent', 'primary'), 'action': ('primary', 'link'),
    'surface-hero': ('surface-raised', 'surface'), 'verdict-soft': ('surface-sunk', 'hover', 'surface'),
    'evidence': ('ink-muted', 'text-muted'), 'danger': ('error',),
}
TYPE_ROLES = {
    'display': ('display', 'brand', 'title', 'headline', 'h1', 'page-title'),
    'body': ('body', 'body1', 'body-md', 'body-lg', 'body-medium', 'text', 'paragraph', 'subtitle1'),
    'mono': ('mono', 'code', 'terminal', 'mono-xs', 'mono-sm', 'mono-md'),
}
RADIUS_ALIASES = {'panel': ('panel', 'hero', 'dialog', 'card', 'xl', 'lg'),
                  'tile': ('tile', 'card', 'md', 'lg'), 'chip': ('chip', 'pill', 'sm')}


def alias_roles(present):
    """Report roles absent from `present`, each named by its first present alias.

    Both brand paths use it, so every DESIGN.md wears the same report roles the
    close gate requires (report_quality BRAND_TOKENS). Returns ({role: alias}, defaulted).
    """
    filled, defaulted = {}, []
    for role, aliases in ROLE_ALIASES.items():
        if role not in present:
            alias = next((a for a in aliases if a in present or a in filled), None)
            if alias:
                filled[role] = alias
            else:
                defaulted.append(role)
    return filled, defaulted


COLOR = re.compile(r'#(?:[0-9a-fA-F]{8}|[0-9a-fA-F]{6}|[0-9a-fA-F]{3,4})\b|rgba?\([0-9.,% ]+\)')
SKIP_DIRS = {'node_modules', 'dist', 'build', 'out', 'coverage', 'target', 'vendor'}


# --- A small YAML subset: the DESIGN.md frontmatter shapes design-spec writes.

def _scalar(text):
    text = text.strip()
    if text[:1] in ('"', "'"):
        quote = text[0]
        end = text.find(quote, 1)
        while quote == "'" and end != -1 and text[end + 1:end + 2] == "'":
            end = text.find(quote, end + 2)
        return text[1:end].replace("''", "'") if end != -1 else text[1:]
    return re.sub(r'\s+#.*$', '', text).strip()


def _flow(text, i=0):
    """Parse a flow collection or scalar at text[i]; return (value, next index)."""
    while i < len(text) and text[i] == ' ':
        i += 1
    if i < len(text) and text[i] in '[{':
        closing = ']' if text[i] == '[' else '}'
        items, i = ([] if closing == ']' else {}), i + 1
        while i < len(text):
            while i < len(text) and text[i] in ' ,':
                i += 1
            if i < len(text) and text[i] == closing:
                return items, i + 1
            if closing == ']':
                value, i = _flow(text, i)
                items.append(value)
            else:
                key, i = _flow_token(text, i, ':')
                value, i = _flow(text, i + 1)
                items[_scalar(key)] = value
        return items, i
    token, i = _flow_token(text, i, ',]}')
    return _scalar(token), i


def _flow_token(text, i, stops):
    start, quote = i, None
    while i < len(text):
        c = text[i]
        if quote:
            quote = None if c == quote else quote
        elif c in '"\'' and (i == start or text[i - 1] in ' :'):
            quote = c
        elif c in stops and (c != ':' or text[i + 1:i + 2] in (' ', '')):
            break
        i += 1
    return text[start:i], i


def _block(lines, i, indent):
    """Parse the block at `indent` from lines[i]; return (value, next index)."""
    if i < len(lines) and lines[i][1].startswith('- '):
        items = []
        while i < len(lines) and lines[i][0] == indent and lines[i][1].startswith('- '):
            items.append(_scalar(lines[i][1][2:]))
            i += 1
        return items, i
    mapping = {}
    while i < len(lines) and lines[i][0] == indent:
        match = re.match(r'''("[^"]*"|'[^']*'|[^:]+?):(?:\s+(.*))?$''', lines[i][1])
        if not match:
            i += 1
            continue
        key, rest = _scalar(match.group(1)), (match.group(2) or '').strip()
        i += 1
        if rest and not rest.startswith('#'):
            mapping[key] = _flow(rest)[0] if rest[0] in '[{' else _scalar(rest)
        elif i < len(lines) and (lines[i][0] > indent or (lines[i][0] == indent and lines[i][1].startswith('- '))):
            mapping[key], i = _block(lines, i, lines[i][0])
        else:
            mapping[key] = None
    return mapping, i


def frontmatter(path):
    """Return (parsed frontmatter, raw head text) or (None, '') without one."""
    text = path.read_text(encoding='utf-8').replace('\r\n', '\n')
    closing = re.search(r'\n---[ \t]*(?:\n|$)', text[3:]) if text.startswith('---\n') else None
    if not closing:
        return None, ''
    head = text[4:3 + closing.start() + 1]
    lines = [(len(line) - len(line.lstrip(' ')), line.strip()) for line in head.splitlines()
             if line.strip() and not line.lstrip().startswith('#')]
    return _block(lines, 0, 0)[0], head


# --- Lifted from cas-release-report's render.py (token_json, design_md).

def merge_tokens(base, override):
    for key, value in override.items():
        if isinstance(value, dict) and isinstance(base.get(key), dict):
            merge_tokens(base[key], value)
        else:
            base[key] = value


def family_css(key, family):
    return '--font-' + key + ':' + ','.join('"' + f + '"' if ' ' in f else f for f in family)


def token_json(defaults, project_root, token_path):
    """CSS from the bundled defaults, overlaid by --tokens or design-tokens.json."""
    tokens = json.loads(defaults.read_text())
    candidates = [project_root / 'design-tokens.json', project_root / 'docs/design/design-tokens.json']
    selected = token_path or next((p for p in candidates if p.is_file()), None)
    if selected:
        merge_tokens(tokens, json.loads(selected.read_text()))
    def colors(scheme):
        values = []
        for key, token in tokens['color'][scheme].items():
            if key.startswith('$'):
                continue
            value = token['$value']
            if not re.fullmatch(r'[a-z][a-z0-9-]*', key) or not re.fullmatch(r'#[0-9a-fA-F]{6}|rgba?\([0-9.,% ]+\)', value):
                raise ValueError('color tokens must use named roles and hex or numeric rgb/rgba values')
            values.append('--' + key + ':' + value)
        return ';'.join(values)
    fonts, families = [], {}
    for key in ('display', 'body', 'mono'):
        family = tokens['typography']['family'][key]['$value']
        if not isinstance(family, list) or not family or any(not re.fullmatch(r'[A-Za-z0-9 _-]+', f) for f in family):
            raise ValueError('font family tokens must be nonempty arrays of local font names')
        fonts.append(family_css(key, family))
        families[key] = {'stack': family, 'face': None}
    light, dark, fonts = colors('light'), colors('dark'), ';'.join(fonts)
    css = (':root{' + light + ';' + fonts + ';color-scheme:light dark}\n'
           '@media(prefers-color-scheme:dark){:root{' + dark + '}}\n'
           '@media print{:root{' + light + ';color-scheme:light}}')
    return css, selected, families


DARK_SCHEME = re.compile(r'@media\s*\(\s*prefers-color-scheme\s*:\s*dark\s*\)')
FONT_FILE = re.compile(r'url\("(\./[\w./-]+\.woff2)"\)')


def _resolve_asset(project_root, owner_path, named, guide_dir=None):
    """Resolve a CSS source or mark asset for repo-local and external --brand-guide suites."""
    if not isinstance(named, str) or not named.strip():
        return None
    token = named.strip()
    candidates = []
    if guide_dir is not None and token.startswith('brand-guide/'):
        candidates.append(guide_dir / token[len('brand-guide/'):])
    candidates.append(owner_path.parent / token)
    candidates.append(project_root / token)
    if (
        guide_dir is not None
        and owner_path.resolve().parent == guide_dir.resolve()
        and token.startswith('../')
    ):
        candidates.append(project_root / token[3:])
    return next((p for p in candidates if p.is_file()), None)


def design_md(project_root, path, meta, head, required=(), nearer_chain=(), warnings=None, local_fonts=(), guide_dir=None):
    """Tokens a DESIGN.md names: its CSS `source` files and `maps` roles.

    Returns None unless the file lists at least one existing .css source and
    a maps block of `role: "--variable"` entries. The CSS is inlined as-is
    (relative .woff2 faces become data URIs), so it may hold only custom
    properties, @media/selector blocks and @font-face rules: no network URL
    and no markup. Each role becomes `--role: var(--variable)`. When a nearer
    file in `nearer_chain` (such as `brand-guide/DESIGN.md`) declares explicit
    value overrides (`colors`, `typography`, `rounded`), those overrides are
    layered after the inherited CSS. Returns (css, unresolved): the `required`
    roles neither declared nor aliased.
    """
    sources = meta.get('source')
    sources = [sources] if isinstance(sources, str) else sources if isinstance(sources, list) else []
    maps = re.search(r'^maps:\n((?:[ \t]+.*\n?)+)', head, re.M)
    if not maps:
        return None
    sheets = []
    for item in sources:
        parts = str(item).split()
        if parts and parts[0].endswith('.css'):
            found = _resolve_asset(project_root, path, parts[0], guide_dir)
            if found:
                sheets.append(found)
    if not sheets:
        return None
    roles = re.findall(r'^\s+([a-z][a-z0-9-]*):\s*"?(--[a-z][\w-]*)"?\s*$', maps.group(1), re.M)
    if not roles:
        return None
    css = []
    for sheet in sheets:
        content = sheet.read_text(encoding='utf-8')
        def font(match):
            face = (sheet.parent / match.group(1)).resolve()
            if not face.is_file() or face.stat().st_size > FACE_BYTES:
                raise ValueError(f'{rel(project_root, path)} font source missing or too large: ' + match.group(1))
            return 'url("data:font/woff2;base64,' + base64.b64encode(face.read_bytes()).decode() + '")'
        content = FONT_FILE.sub(font, content)
        if '</' in content or '@import' in content or re.search(r'url\(\s*(?!["\']?data:)', content):
            raise ValueError(f'{rel(project_root, path)} CSS sources may hold only tokens and local font faces: ' + sheet.name)
        # Print is always the light set: a dark-scheme block applies on screen only.
        css.append(DARK_SCHEME.sub('@media screen and (prefers-color-scheme: dark)', content))
    # A role named like its variable is already defined; aliasing it would be a cycle.
    aliases = ['--' + role + ':var(' + name + ')' for role, name in roles if '--' + role != name]
    # Declared roles stay authoritative; a report role neither maps nor sheets
    # define takes the project's semantic alias, as value keys do.
    present = {role for role, _ in roles} | set(re.findall(r'--([a-z][a-z0-9-]*)\s*:', '\n'.join(css)))
    override_css, override_roles = value_overrides(
        project_root, nearer_chain, warnings if warnings is not None else [], local_fonts
    )
    present |= override_roles
    filled = alias_roles(present)[0]
    aliases += ['--' + role + ':var(--' + alias + ')' for role, alias in filled.items()]
    unresolved = [role for role in required if role not in present and role not in filled]
    blocks = css + [':root{' + ';'.join(aliases) + '}']
    if override_css:
        blocks.append(override_css)
    return '\n'.join(blocks), unresolved


# --- design-spec value keys: colors, typography, rounded.

def color_value(value):
    match = COLOR.search(str(value)) if value is not None else None
    return match.group(0) if match else None


def families(value):
    if isinstance(value, dict):
        value = value.get('fontFamily') or value.get('family') or value.get('$value')
    if isinstance(value, list):
        names = [str(v) for v in value]
    elif isinstance(value, str):
        names = [part.strip().strip('"\'') for part in value.split(',')]
    else:
        return []
    return [name for name in names if name]


def pick_type(typography, fill_missing=True):
    """Return {role: [family names]} for display, body and mono."""
    if not isinstance(typography, dict):
        return {}
    named = typography.get('families') or typography.get('family')
    if isinstance(named, dict):
        return {role: families(named.get(role)) for role in TYPE_ROLES if families(named.get(role))}
    picked = {}
    for role, keys in TYPE_ROLES.items():
        found = next((families(typography[k]) for k in keys if families(typography.get(k))), None)
        if not found and role == 'mono':
            found = next((families(v) for k, v in typography.items() if ('mono' in k or 'code' in k) and families(v)), None)
        if found:
            picked[role] = found
    if fill_missing:
        if 'body' not in picked:
            first = next((families(v) for v in typography.values() if families(v)), None)
            if first:
                picked['body'] = first
        if 'display' not in picked and 'body' in picked:
            picked['display'] = picked['body']
    return picked


def woff2_files(design_dir):
    """Local .woff2 files under the DESIGN.md directory, outside dependencies and builds."""
    found = []
    for directory, dirs, files in os.walk(design_dir):
        dirs[:] = sorted(d for d in dirs if not d.startswith('.') and d not in SKIP_DIRS)
        found.extend(Path(directory) / name for name in sorted(files) if name.lower().endswith('.woff2'))
    return found


def local_face(faces, family):
    """The .woff2 named for a family, preferring a regular or variable cut."""
    wanted = re.sub(r'[\s_-]', '', family.lower())
    named = [face for face in faces if re.sub(r'[\s_-]', '', face.name.lower()).startswith(wanted)]
    named.sort(key=lambda face: 0 if re.search(r'regular|variable', face.name.lower()) else 1)
    return named[0] if named else None


def _font_decl(project_root, role, names, local, warnings, faces):
    stack = names + ([] if names and names[-1] in GENERIC_FAMILIES else
                     [f for f in FALLBACK_STACK[role] if f not in names])
    face = None
    if names and names[0] not in GENERIC_FAMILIES:
        found = local_face(local, names[0])
        if found and found.stat().st_size <= FACE_BYTES:
            face = rel(project_root, found)
            faces.append('@font-face{font-family:"' + names[0] + '";font-display:swap;src:url("data:font/woff2;base64,'
                         + base64.b64encode(found.read_bytes()).decode() + '") format("woff2")}')
        elif not any(w.startswith(f'no local .woff2 for {names[0]};') for w in warnings):
            warnings.append(f'no local .woff2 for {names[0]}; {role} text falls back to: ' + ', '.join(stack))
    return family_css(role, stack), {'stack': stack, 'face': face}


def value_overrides(project_root, nearer_chain, warnings, local_fonts=()):
    """Explicit color/typography/rounded overrides declared by nearer DESIGN.md files."""
    if not nearer_chain:
        return None, set()
    colors, typography, rounded = {}, {}, {}
    for _, meta, *_ in reversed(nearer_chain):
        for target, key in ((colors, 'colors'), (typography, 'typography'), (rounded, 'rounded')):
            if isinstance(meta.get(key), dict):
                target.update(meta[key])
    roles = {}
    for role, value in colors.items():
        color = color_value(value)
        if re.fullmatch(r'[a-z][a-z0-9-]*', str(role)) and color:
            roles[role] = color
    css_vars = ['--' + role + ':' + value for role, value in roles.items()]
    faces, picked = [], pick_type(typography, fill_missing=False)
    for role in ('display', 'body', 'mono'):
        if role not in picked:
            continue
        names = [n for n in picked[role] if re.fullmatch(r'[A-Za-z0-9 _-]+', n)]
        if names:
            decl, _ = _font_decl(project_root, role, names, local_fonts, warnings, faces)
            css_vars.append(decl)
    for name, value in rounded.items():
        if re.fullmatch(r'[a-z0-9][a-z0-9-]*', str(name)) and re.fullmatch(r'[0-9.]+(?:px|rem|em|%)?', str(value)):
            css_vars.append('--radius-' + str(name) + ':' + str(value))
    for role, keys in RADIUS_ALIASES.items():
        value = next((rounded[k] for k in keys if k in rounded and k != role), None)
        if role not in rounded and value is not None and re.fullmatch(r'[0-9.]+(?:px|rem|em|%)?', str(value)):
            css_vars.append('--radius-' + role + ':' + str(value))
    if not css_vars and not faces:
        return None, set()
    css = '\n'.join(faces + ([':root{' + ';'.join(css_vars) + '}'] if css_vars else []))
    return css, set(roles)


def value_keys(project_root, chain, warnings, local_fonts=()):
    """CSS from the merged colors/typography/rounded values, or None without colors."""
    colors, typography, rounded = {}, {}, {}
    for path, meta in reversed(chain):  # ancestor first; the nearer file overrides
        for target, key in ((colors, 'colors'), (typography, 'typography'), (rounded, 'rounded')):
            if isinstance(meta.get(key), dict):
                target.update(meta[key])
    roles = {}
    for role, value in colors.items():
        color = color_value(value)
        if re.fullmatch(r'[a-z][a-z0-9-]*', str(role)) and color:
            roles[role] = color
    if not roles:
        return None
    filled, defaulted = alias_roles(roles)
    for role, alias in filled.items():
        roles[role] = roles[alias]
    css_vars = ['--' + role + ':' + value for role, value in roles.items()]
    faces, picked, type_receipt = [], pick_type(typography), {}
    local = list(local_fonts)
    for role in ('display', 'body', 'mono'):
        names = [n for n in picked.get(role, []) if re.fullmatch(r'[A-Za-z0-9 _-]+', n)]
        decl, receipt_entry = _font_decl(project_root, role, names, local, warnings, faces)
        css_vars.append(decl)
        type_receipt[role] = receipt_entry
    for name, value in rounded.items():
        if re.fullmatch(r'[a-z0-9][a-z0-9-]*', str(name)) and re.fullmatch(r'[0-9.]+(?:px|rem|em|%)?', str(value)):
            css_vars.append('--radius-' + str(name) + ':' + str(value))
    for role, keys in RADIUS_ALIASES.items():
        value = next((rounded[k] for k in keys if k in rounded and k != role), None)
        if role not in rounded and value is not None and re.fullmatch(r'[0-9.]+(?:px|rem|em|%)?', str(value)):
            css_vars.append('--radius-' + role + ':' + str(value))
    # Value keys carry one scheme: print and screen both wear it.
    css = '\n'.join(faces + [':root{' + ';'.join(css_vars) + ';color-scheme:light}'])
    return css, {'roles': len(roles), 'defaulted': defaulted}, type_receipt


# --- Target project, brand-guide/, DESIGN.md chain, conflicts, revision and mark.

def _add_problem(problems, code, message):
    if not any(c == code and m == message for c, m in problems):
        problems.append((code, message))


def _config_project_id(root):
    cfg = root / '.cas/config.toml'
    if not cfg.is_file():
        return None
    try:
        raw = cfg.read_text(encoding='utf-8')
    except (OSError, UnicodeDecodeError):
        return None
    try:
        import tomllib
        data = tomllib.loads(raw)
        cid = (data.get('project') or {}).get('canonical_id')
        if isinstance(cid, str) and cid.strip():
            return cid.strip()
    except Exception:
        match = re.search(r'(?ms)^\[project\]\s*$.*?^canonical_id\s*=\s*["\']([^"\']+)["\']', raw)
        if match and match.group(1).strip():
            return match.group(1).strip()
    return None


def project_name(root, chain, profile):
    """Best target project identifier for the receipt."""
    cid = _config_project_id(root)
    if cid:
        return cid
    for _, meta, _ in chain:
        name = meta.get('name')
        if isinstance(name, str) and name.strip():
            return name.strip()
    customer = (profile or {}).get('customer')
    if isinstance(customer, str) and customer.strip():
        return customer.strip()
    return root.name


def rel(root, path):
    resolved = Path(path).resolve()
    try:
        return resolved.relative_to(root).as_posix()
    except ValueError:
        return str(resolved)


def revision(root, path):
    resolved = Path(path).resolve()
    try:
        rel_path = resolved.relative_to(root).as_posix()
        git_root = root
    except ValueError:
        rel_path = resolved.name
        git_root = resolved.parent
    try:
        done = subprocess.run(['git', '-C', str(git_root), 'log', '-1', '--format=%h', '--', rel_path],
                              capture_output=True, text=True, timeout=10)
    except (OSError, subprocess.SubprocessError):
        return None
    return done.stdout.strip() or None


def file_digest(path):
    return 'sha256:' + hashlib.sha256(Path(path).read_bytes()).hexdigest()[:12]


def find_guide(root, guide_override, warnings, problems):
    """Resolve the target repo's root `brand-guide/` or explicit `--brand-guide <dir>`.

    Returns (guide_receipt_or_None, guide_design_path_or_None, guide_dir_or_None).
    """
    if guide_override is not None:
        guide_dir = Path(guide_override).resolve()
        found_by = 'explicit'
        if not guide_dir.is_dir():
            _add_problem(problems, 'brand-guide-invalid', f'--brand-guide {guide_override} is not a directory')
            return None, None, None
    else:
        guide_dir = root / 'brand-guide'
        found_by = 'repo'
        if not guide_dir.exists() and not guide_dir.is_symlink():
            return None, None, None
        if not guide_dir.is_dir():
            _add_problem(problems, 'brand-guide-invalid', 'brand-guide exists but is not a directory')
            return None, None, None
    label = rel(root, guide_dir)
    readme = guide_dir / 'README.md'
    guide_design = guide_dir / 'DESIGN.md'
    guide = None
    if readme.exists() or readme.is_symlink():
        if not readme.is_file():
            _add_problem(problems, 'brand-guide-invalid', f'{label}/README.md is not a readable file')
        else:
            try:
                text = readme.read_text(encoding='utf-8')
            except (OSError, UnicodeDecodeError):
                _add_problem(problems, 'brand-guide-invalid', f'{label}/README.md is unreadable')
            else:
                if not text.strip():
                    _add_problem(problems, 'brand-guide-invalid', f'{label}/README.md is empty')
                else:
                    guide = {
                        'path': rel(root, readme),
                        'revision': revision(root, readme),
                        'digest': file_digest(readme),
                        'found_by': found_by,
                    }
    design_path = None
    if guide_design.exists() or guide_design.is_symlink():
        if not guide_design.is_file():
            _add_problem(problems, 'brand-guide-invalid', f'{label}/DESIGN.md is not a readable file')
        else:
            design_path = guide_design
    has_guide_error = any(code == 'brand-guide-invalid' for code, _ in problems)
    if guide is None and design_path is None and not has_guide_error:
        _add_problem(problems, 'brand-guide-invalid', f'{label}/ has neither README.md nor DESIGN.md')
    elif guide is None and design_path is not None and not has_guide_error:
        warnings.append(f'{label}/DESIGN.md exists without {label}/README.md')
    return guide, design_path, guide_dir


def _clean_cell(value):
    value = value.strip().strip('`').strip()
    if not value or ('<<' in value and '>>' in value) or value.lower() in ('none', 'system', 'n/a'):
        return None
    return value


def delivery_meta(root):
    """Parse docs/sow/DELIVERY.md frontmatter and `## Brand` table."""
    path = root / 'docs/sow/DELIVERY.md'
    if not path.is_file():
        return {}
    meta = {}
    try:
        fm = frontmatter(path)[0] or {}
    except (OSError, UnicodeDecodeError):
        return {}
    for key in ('design_md', 'logo', 'fonts'):
        val = fm.get(key)
        if isinstance(val, str):
            cleaned = _clean_cell(val)
            if cleaned:
                meta[key] = cleaned
        elif isinstance(val, list):
            cleaned = [c for c in (_clean_cell(str(v)) for v in val) if c]
            if cleaned:
                meta[key] = cleaned
    try:
        text = path.read_text(encoding='utf-8').replace('\r\n', '\n')
    except (OSError, UnicodeDecodeError):
        return meta
    in_brand = False
    for line in text.splitlines():
        stripped = line.strip()
        if re.match(r'^##\s+', stripped):
            in_brand = bool(re.match(r'^##\s+Brand\b', stripped, re.I))
            continue
        if not in_brand or not stripped.startswith('|'):
            continue
        cells = [c.strip() for c in stripped.strip('|').split('|')]
        if len(cells) < 2:
            continue
        key = cells[0].strip('` ').lower()
        if key in ('design_md', 'logo', 'fonts'):
            cleaned = _clean_cell(cells[1])
            if cleaned:
                meta[key] = cleaned
    return meta


def nested_designs(root):
    found = []
    for pattern in ('*/DESIGN.md', '*/*/DESIGN.md'):
        for path in root.glob(pattern):
            parts = path.relative_to(root).parts[:-1]
            if not any(p.startswith('.') or p in SKIP_DIRS or p == 'brand-guide' for p in parts):
                found.append(path)
    return sorted(found)


def find_design(root, guide_design, profile, delivery, surface, problems):
    """Return (path, how) for the DESIGN.md the deliverable wears, or (None, None)."""
    if guide_design is not None:
        return guide_design, 'brand-guide'
    named = profile.get('design')
    if isinstance(named, str) and named.strip():
        path = root / named.strip()
        if path.is_file():
            return path, 'profile'
        _add_problem(problems, 'profile-design-missing', f'docs/deliverables/PROFILE.md names {named.strip()}, which does not exist')
    sow_design = delivery.get('design_md')
    if isinstance(sow_design, str) and sow_design.strip():
        path = root / sow_design.strip()
        if path.is_file():
            return path, 'delivery'
        _add_problem(problems, 'delivery-design-missing', f'docs/sow/DELIVERY.md names {sow_design.strip()}, which does not exist')
    if surface:
        directory = (root / surface).resolve()
        directory = directory.parent if directory.is_file() else directory
        while directory == root or root in directory.parents:
            if (directory / 'DESIGN.md').is_file():
                return directory / 'DESIGN.md', 'surface'
            directory = directory.parent
    if (root / 'DESIGN.md').is_file():
        return root / 'DESIGN.md', 'root'
    nested = nested_designs(root)
    if len(nested) == 1:
        return nested[0], 'nested'
    if nested:
        _add_problem(problems, 'ambiguous-design-md', 'several DESIGN.md files and none at the root: '
                     + ', '.join(rel(root, p) for p in nested) + '; pass --surface')
    return None, None


def _resolve_inherit(root, current_path, parent, guide_dir=None):
    token = parent.strip()
    is_external_guide = False
    if guide_dir is not None:
        try:
            guide_dir.resolve().relative_to(root)
        except ValueError:
            is_external_guide = current_path.resolve().parent == guide_dir.resolve()
    candidates = []
    if is_external_guide:
        if token.startswith('../'):
            candidates.append(root / token[3:])
        else:
            candidates.append(guide_dir / token)
            candidates.append(root / token)
    else:
        candidates.append(root / token)
        candidates.append(current_path.parent / token)
    return next((p for p in candidates if p.is_file()), None)


def inherits_chain(root, path, warnings, problems, guide_dir=None):
    """[(path, meta, head)] from the chosen DESIGN.md through `inherits:` files."""
    chain, seen = [], set()
    while path and path.resolve() not in seen and len(chain) < 6:
        seen.add(path.resolve())
        try:
            meta, head = frontmatter(path)
        except (OSError, UnicodeDecodeError):
            _add_problem(problems, 'design-md-unusable', f'{rel(root, path)} is unreadable')
            break
        if meta is None:
            warnings.append(f'{rel(root, path)} has no YAML frontmatter')
            meta = {}
        chain.append((path, meta, head))
        parent = meta.get('inherits')
        path = None
        if isinstance(parent, str) and parent.strip().endswith('.md'):
            path = _resolve_inherit(root, chain[-1][0], parent, guide_dir)
            if path is None:
                _add_problem(problems, 'inherits-missing',
                             f'{rel(root, chain[-1][0])} inherits {parent.strip()}, which does not exist')
    return chain


def check_guide_project_identity(root, chain, how, problems):
    """If brand-guide/DESIGN.md declares `project:`, verify it matches the target checkout."""
    if how != 'brand-guide' or not chain:
        return
    declared = chain[0][1].get('project')
    if not isinstance(declared, str) or not declared.strip():
        return
    repo_id = _config_project_id(root)
    if not repo_id:
        return
    norm = lambda s: re.sub(r'[^a-z0-9]+', '', s.lower())
    if norm(declared) != norm(repo_id):
        _add_problem(
            problems,
            'brand-guide-project-mismatch',
            f'{rel(root, chain[0][0])} declares project {declared.strip()!r}, which does not match target project {repo_id!r}',
        )


def check_design_references(root, chain, how, profile, delivery, warnings, problems):
    """Warn when PROFILE.md or DELIVERY.md differs from a winning brand-guide; hold missing refs without a guide."""
    chain_paths = {p.resolve() for p, _, _ in chain}
    checks = (
        ('docs/deliverables/PROFILE.md', 'profile-design-missing', profile.get('design')),
        ('docs/sow/DELIVERY.md', 'delivery-design-missing', delivery.get('design_md')),
    )
    for label, missing_code, named in checks:
        if not isinstance(named, str) or not named.strip():
            continue
        target = root / named.strip()
        if not target.is_file():
            msg = f'{label} names {named.strip()}, which does not exist'
            if how == 'brand-guide':
                warnings.append(f'{msg} ({rel(root, chain[0][0])} wins)')
            else:
                _add_problem(problems, missing_code, msg)
        elif chain_paths and target.resolve() not in chain_paths:
            warnings.append(
                f'{label} names {rel(root, target)}, which differs from resolved {rel(root, chain[0][0])} '
                f'({rel(root, chain[0][0])} wins)'
            )


def profile_meta(root):
    """docs/deliverables/PROFILE.md frontmatter, with `none` values dropped."""
    path = root / 'docs/deliverables/PROFILE.md'
    try:
        meta = (frontmatter(path)[0] or {}) if path.is_file() else {}
    except (OSError, UnicodeDecodeError):
        meta = {}
    return {k: v for k, v in meta.items() if v not in (None, '', 'none', ['none'])}


def named_fonts(root, value):
    named = value or []
    named = [part.strip().strip('`') for part in named.split(',')] if isinstance(named, str) else [str(v).strip().strip('`') for v in named]
    return [root / name for name in named if name.endswith('.woff2') and (root / name).is_file()]


def collect_local_fonts(root, chain, profile, delivery, guide_dir=None):
    """Local .woff2 files in priority order: PROFILE, DELIVERY, brand-guide/, then chain dirs."""
    found, seen = [], set()
    def add(path):
        resolved = path.resolve()
        if resolved not in seen:
            seen.add(resolved)
            found.append(path)
    for font in named_fonts(root, (profile or {}).get('fonts')):
        add(font)
    for font in named_fonts(root, (delivery or {}).get('fonts')):
        add(font)
    active_guide = guide_dir if guide_dir is not None else (root / 'brand-guide')
    if active_guide.is_dir():
        for font in woff2_files(active_guide):
            add(font)
    for path, _, _ in chain:
        for font in woff2_files(path.parent):
            add(font)
    return found


def _find_mark_candidate(root, owner_path, named, guide_dir=None):
    candidate = _resolve_asset(root, owner_path, named, guide_dir)
    if candidate is None:
        return None
    kind = MARK_TYPES.get(candidate.suffix.lower())
    if kind and candidate.stat().st_size <= FACE_BYTES:
        return candidate, kind
    return None


def brand_mark(root, chain, profile=None, delivery=None, warnings=None, guide_dir=None):
    """The DESIGN.md chain's `brand-mark`, else PROFILE.md `mark`, else DELIVERY.md `logo`."""
    marks = [(path, meta.get('brand-mark')) for path, meta, _ in chain]
    marks.append((root / 'docs/deliverables/PROFILE.md', (profile or {}).get('mark')))
    delivery_path = root / 'docs/sow/DELIVERY.md'
    delivery_logo = (delivery or {}).get('logo')
    marks.append((delivery_path, delivery_logo))
    chosen, chosen_uri = None, None
    chosen_file = None
    for path, named in marks:
        found = _find_mark_candidate(root, path, named, guide_dir)
        if found:
            candidate, kind = found
            chosen_file = candidate.resolve()
            chosen_uri = 'data:' + kind + ';base64,' + base64.b64encode(candidate.read_bytes()).decode()
            chosen = {'path': rel(root, candidate), 'bytes': candidate.stat().st_size}
            break
    if warnings is not None and isinstance(delivery_logo, str) and delivery_logo.strip():
        dl_found = _find_mark_candidate(root, delivery_path, delivery_logo, guide_dir)
        if dl_found is None:
            warnings.append(f'docs/sow/DELIVERY.md names logo {delivery_logo.strip()}, which is missing or unsupported')
        elif chosen_file is not None and dl_found[0].resolve() != chosen_file:
            warnings.append(
                f'docs/sow/DELIVERY.md names logo {rel(root, dl_found[0])}, which differs from resolved mark {chosen["path"]}'
            )
    return chosen, chosen_uri


NO_FALLBACK_CODES = {'no-design-md', 'design-md-unusable', 'ambiguous-design-md'}


def resolve(project_root, *, defaults, tokens=None, audience='internal', surface=None, brand_guide=None, required=()):
    """Return {receipt, css, mark_uri}; css is None when a finding refuses the brand."""
    root = Path(project_root).resolve()
    profile = profile_meta(root)
    delivery = delivery_meta(root)
    warnings, findings, problems = [], [], []
    receipt = {'schema': 'cas.deliverable.brand/1', 'audience': audience, 'root': str(root),
               'project': None, 'source': None, 'guide': None, 'design': None,
               'tokens': None, 'type': None, 'mark': None}
    css, mark_uri, chain = None, None, []
    guide, guide_design, guide_dir = find_guide(root, brand_guide, warnings, problems)
    receipt['guide'] = guide
    guide_managed = (guide is not None or guide_design is not None or brand_guide is not None)
    if tokens:
        design, _ = find_design(root, guide_design, profile, delivery, surface, [])
        if design:
            chain = inherits_chain(root, design, [], [], guide_dir)
        if guide_managed and audience == 'customer':
            findings.append({
                'code': 'tokens-override-guide',
                'message': '--tokens cannot override a brand-guide-managed customer deliverable; edit brand-guide/DESIGN.md or omit --tokens',
            })
            for code, message in problems:
                findings.append({'code': code, 'message': message})
        else:
            css, _, receipt['type'] = token_json(defaults, root, Path(tokens))
            receipt['source'], receipt['tokens'] = 'tokens', {'path': str(tokens)}
            overridden = []
            if guide:
                overridden.append(guide['path'])
            if design:
                overridden.append(rel(root, design))
            if overridden:
                warnings.append('--tokens overrides ' + ' and '.join(overridden))
            warnings.extend(message for _, message in problems)
    else:
        design, how = find_design(root, guide_design, profile, delivery, surface, problems)
        if design:
            chain = inherits_chain(root, design, warnings, problems, guide_dir)
            if chain:
                receipt['design'] = {'path': rel(root, design), 'revision': revision(root, design), 'found_by': how,
                                     'inherits': [{'path': rel(root, p), 'revision': revision(root, p)} for p, _, _ in chain[1:]]}
                final = chain[-1][1].get('inherits')
                if isinstance(final, str) and final.strip() and not final.strip().endswith('.md'):
                    receipt['design']['inherits_base'] = final.strip()
        check_guide_project_identity(root, chain, how, problems)
        check_design_references(root, chain, how, profile, delivery, warnings, problems)
        if chain:
            local_fonts = collect_local_fonts(root, chain, profile, delivery, guide_dir)
            for idx, (path, meta, head) in enumerate(chain):
                try:
                    css, unresolved = design_md(
                        root, path, meta, head, required,
                        nearer_chain=chain[:idx], warnings=warnings, local_fonts=local_fonts,
                        guide_dir=guide_dir,
                    ) or (None, [])
                except ValueError as error:
                    warnings.append(str(error) + '; using its design-spec value keys')
                if css and unresolved:
                    # The report close gate requires these roles; refuse now, not at close.
                    message = (f'{rel(root, path)} maps declare no report role or alias for: '
                               + ', '.join('--' + role for role in unresolved))
                    _add_problem(problems, 'brand-roles-unresolved', message)
                if css:
                    receipt['source'], receipt['type'] = 'design-md-css', {'faces_inlined': css.count('data:font/woff2')}
                    receipt['tokens'] = {'from': rel(root, path)}
                    if idx > 0:
                        receipt['tokens']['overridden_by'] = [rel(root, p) for p, _, _ in chain[:idx]]
                    break
            if not css:
                found = value_keys(root, [(p, m) for p, m, _ in chain], warnings, local_fonts)
                if found:
                    css, receipt['tokens'], receipt['type'] = found
                    receipt['source'] = 'design-md-values'
                else:
                    _add_problem(problems, 'design-md-unusable',
                                 f'{rel(root, design)} has neither CSS sources with maps '
                                 'nor colors values the deliverable can wear')
            if css:
                receipt['mark'], mark_uri = brand_mark(root, chain, profile, delivery, warnings, guide_dir)
                if not receipt['mark']:
                    warnings.append(f'{rel(root, design)} names no brand-mark the deliverable can inline')
        elif not design and not problems:
            _add_problem(problems, 'no-design-md', f'no DESIGN.md in {root}; run design-spec to create one')
        if audience == 'customer':
            for code, message in problems:
                suffix = '; a customer deliverable never wears the bundled defaults' if code in NO_FALLBACK_CODES else ''
                findings.append({'code': code, 'message': message + suffix})
            if findings:
                css, mark_uri = None, None
                receipt['source'] = None
        else:
            warnings.extend(message for _, message in problems)
            if css is None:
                css, selected, receipt['type'] = token_json(defaults, root, None)
                receipt['source'] = 'design-tokens-json' if selected else 'defaults'
                receipt['tokens'] = {'path': rel(root, selected)} if selected else None
    receipt['project'] = project_name(root, chain, profile)
    receipt['warnings'], receipt['findings'] = warnings, findings
    return {'receipt': receipt, 'css': css, 'mark_uri': mark_uri}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--root', default=Path('.'), type=Path)
    parser.add_argument('--defaults', required=True, type=Path)
    parser.add_argument('--tokens', type=Path)
    parser.add_argument('--surface', type=Path)
    parser.add_argument('--brand-guide', type=Path)
    parser.add_argument('--audience', choices=('internal', 'customer'), default='internal')
    parser.add_argument('--required-roles', default='', help='comma-separated roles the report close gate requires')
    args = parser.parse_args()
    try:
        result = resolve(args.root, defaults=args.defaults, tokens=args.tokens,
                         audience=args.audience, surface=args.surface,
                         brand_guide=args.brand_guide,
                         required=[role for role in args.required_roles.split(',') if role])
    except (ValueError, KeyError, OSError, TypeError) as error:
        parser.exit(2, 'brand: ' + str(error) + '\n')
    json.dump(result, sys.stdout)


if __name__ == '__main__':
    main()
