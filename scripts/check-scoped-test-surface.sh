#!/usr/bin/env bash
#
# Check whether one scoped-test invocation covers the committed source and
# integration-test surfaces it is being offered as proof for. This intentionally
# does not run cargo: run-scoped-tests.sh owns execution and calls this only
# after Cargo has reported a real, nonzero test count.

set -euo pipefail

# `SCOPED_PROOF_TARGET_BRANCH` carries the declared WorkTarget branch when the
# caller has not already resolved it to SCOPED_PROOF_BASE. The checker resolves
# the task's own baseline instead of assuming that every worker diff starts at
# origin/main.
target_branch="${SCOPED_PROOF_TARGET_BRANCH:-}"

usage() {
    echo "usage: $0 [--base <git-ref>] [--resolve-targets] [--paths-from-stdin] -- [cargo/nextest arguments]" >&2
    exit 2
}

base_ref=""
resolve_targets=false
paths_from_stdin=false
while [[ $# -gt 0 ]]; do
    case "$1" in
        --base)
            [[ $# -ge 2 ]] || usage
            base_ref="$2"
            shift 2
            ;;
        --resolve-targets)
            resolve_targets=true
            shift
            ;;
        --paths-from-stdin)
            paths_from_stdin=true
            shift
            ;;
        --)
            shift
            break
            ;;
        *) usage ;;
    esac
done

[[ $# -gt 0 || "$resolve_targets" == true ]] || usage
requested_args=("$@")

repo_root="$(git rev-parse --show-toplevel 2>/dev/null)" || {
    echo "SCOPED PROOF SURFACE: cannot inspect the committed diff outside a Git repository." >&2
    exit 2
}
cd "$repo_root"

find_package_dir() {
    local path="$1" member
    path_package_dir=""
    case "$path" in
        cas-cli/src/*|cas-cli/tests/*|.codex/hooks.json)
            path_package_dir=cas-cli
            ;;
        crates/*)
            member="${path#crates/}"
            case "${member#*/}" in
                src/*|tests/*) path_package_dir="crates/${member%%/*}" ;;
            esac
            ;;
    esac
}

resolve_test_target_name() {
    local wanted="$1" suite target
    if [[ -n "$consolidated_target_map" ]]; then
        while IFS='|' read -r suite target; do
            if [[ "$suite" == "$wanted" ]]; then
                printf '%s\n' "$target"
                return 0
            fi
        done <<<"$consolidated_target_map"
    fi
    printf '%s\n' "$wanted"
}

is_consolidated_target() {
    local suite target
    while IFS='|' read -r suite target; do
        [[ "$target" == "$1" && "$suite" != "$target" ]] && return 0
    done <<<"$consolidated_target_map"
    return 1
}

# Proof scope comes from committed Git paths, so use Git for discovery too.
# A PATH-provided rg is unnecessary and can stall before main (cas-81bc),
# exhausting close's checker budget even for a tiny diff. No probe is needed.
grep_backend=git

run_test_path_search() {
    local mode="$1" pattern
    shift
    # One alternation lets Git compile a single regex instead of evaluating
    # hundreds of separate -e patterns. Stdin keeps large deliveries clear of
    # argv limits; fixed literals stay on separate lines for exact OR matching.
    {
        if [[ "$mode" == regex ]]; then
            printf -v pattern '%s|' "$@"
            printf '%s\n' "${pattern%|}"
        else
            printf '%s\n' "$@"
        fi
    } |
    case "$mode" in
        regex)
            git grep --no-color -l -E -f - -- "${tracked_rust_test_paths[@]}"
            ;;
        fixed)
            git grep --no-color -l -F -f - -- "${tracked_rust_test_paths[@]}"
            ;;
        *)
            return 2
            ;;
    esac
}

search_test_paths() {
    local mode="$1" matches search_status
    shift
    if matches="$(run_test_path_search "$mode" "$@")"; then
        [[ -n "$matches" ]] || return 0
        printf '%s\n' "$matches" | sort -u
    else
        search_status=$?
        return "$search_status"
    fi
}

if [[ -z "$base_ref" ]]; then
    if [[ -n "$target_branch" ]]; then
        base_ref="$target_branch"
    elif git rev-parse --verify --quiet origin/main >/dev/null; then
        base_ref="origin/main"
    elif git rev-parse --verify --quiet main >/dev/null; then
        base_ref="main"
    else
        base_ref="HEAD^"
    fi
fi

merge_base="$(git merge-base "$base_ref" HEAD 2>/dev/null)" || {
    echo "SCOPED PROOF SURFACE: cannot find a merge-base between '$base_ref' and HEAD." >&2
    exit 2
}
if [[ "$resolve_targets" == true ]]; then
    # Keep --resolve-targets stdout machine-readable for the runner and send
    # the human-facing baseline diagnostic to stderr.
    echo "SCOPED_PROOF SURFACE: base=${base_ref} merge-base=${merge_base}" >&2
else
    echo "SCOPED_PROOF SURFACE: base=${base_ref} merge-base=${merge_base}"
fi

changed_paths=()
if [[ "$paths_from_stdin" == true ]]; then
    while IFS= read -r path; do
        [[ -n "$path" ]] && changed_paths+=("$path")
    done
else
    # A rename has two paths. Keep the source side when a move changes package
    # ownership so the receiving crate can't supply proof for the old crate.
    while IFS= read -r -d '' status && IFS= read -r -d '' path; do
        case "$status" in
            R*)
                IFS= read -r -d '' destination
                find_package_dir "$path"
                source_package_dir="$path_package_dir"
                find_package_dir "$destination"
                if [[ "$source_package_dir" != "$path_package_dir" ]]; then
                    changed_paths+=("$path")
                fi
                path="$destination"
                ;;
            C*) IFS= read -r -d '' path ;;
        esac
        changed_paths+=("$path")
    done < <(git diff --find-renames --name-status -z "$merge_base" HEAD)
fi

lib_requested=false
tests_requested=false
target_selection=false
workspace_requested=false
narrowing_expression=false
exact_filter=false
packages=()
excluded_packages=()
test_targets=()
filters=()
skip_filters=()

record_filter_expression() {
    local expression="$1"
    # Keep the runner's documented single-test exclusion. Arbitrary filter
    # expressions can select none of a requested package's tests.
    if [[ ! "$expression" =~ ^not\ test\(=[[:alnum:]_:]+\)$ &&
        ! "$expression" =~ ^not\(test\(=[[:alnum:]_:]+\)\)$ ]]; then
        narrowing_expression=true
    fi
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --lib)
            lib_requested=true
            target_selection=true
            ;;
        --tests|--all-targets)
            tests_requested=true
            target_selection=true
            ;;
        --test)
            [[ $# -ge 2 ]] || usage
            test_targets+=("$2")
            target_selection=true
            shift
            ;;
        --test=*)
            test_targets+=("${1#*=}")
            target_selection=true
            ;;
        -p|--package)
            [[ $# -ge 2 ]] || usage
            packages+=("$2")
            shift
            ;;
        --package=*) packages+=("${1#*=}") ;;
        -p?*) packages+=("${1#-p}") ;;
        --workspace|--all) workspace_requested=true ;;
        --exclude)
            [[ $# -ge 2 ]] || usage
            excluded_packages+=("$2")
            shift
            ;;
        --exclude=*) excluded_packages+=("${1#*=}") ;;
        --bin|--example|--bench)
            [[ $# -ge 2 ]] || usage
            target_selection=true
            shift
            ;;
        --bin=*|--example=*|--bench=*|--bins|--examples|--benches|--doc)
            target_selection=true
            ;;
        -E|--filter|--filter-expr|--filterset)
            [[ $# -ge 2 ]] || usage
            record_filter_expression "$2"
            shift
            ;;
        --filter=*|--filter-expr=*|--filterset=*) record_filter_expression "${1#*=}" ;;
        -E?*)
            filter_expression="${1#-E}"
            record_filter_expression "${filter_expression#=}"
            ;;
        --exact) exact_filter=true ;;
        --skip)
            [[ $# -ge 2 ]] || usage
            skip_filters+=("$2")
            shift
            ;;
        --skip=*) skip_filters+=("${1#*=}") ;;
        --*)
            ;;
        *)
            filters+=("$1")
            ;;
    esac
    shift
done

contains_exact() {
    local wanted="$1" value
    shift
    for value in "$@"; do
        [[ "$value" == "$wanted" ]] && return 0
    done
    return 1
}

package_matches() {
    local name="$1" spec
    shift
    for spec in "$@"; do
        [[ "$name" == ${spec%%[@:]*} ]] && return 0
    done
    return 1
}

package_selected() {
    if "$workspace_requested"; then
        ! package_matches "$package_name" "${excluded_packages[@]}"
    elif [[ ${#packages[@]} -gt 0 ]]; then
        package_matches "$package_name" "${packages[@]}"
    else
        # Legacy cas-cli invocations did not need an explicit package selector.
        [[ "$package_dir" == cas-cli ]]
    fi
}

manifest_package_name() {
    awk '
        /^[[:space:]]*\[package\][[:space:]]*(#.*)?$/ { in_package=1; next }
        /^[[:space:]]*\[/ { in_package=0 }
        in_package && /^[[:space:]]*name[[:space:]]*=/ {
            split($0, fields, /["\047]/)
            print fields[2]
            exit
        }
    ' "$1"
}

manifest_test_target_for_path() {
    local test_path wanted
    test_path="$1"
    wanted="${test_path#"$package_dir/"}"
    [[ -f "$package_dir/Cargo.toml" ]] || return 1
    awk -v wanted="$wanted" '
        function value(line) {
            sub(/^[^\"]*\"/, "", line)
            sub(/\".*$/, "", line)
            return line
        }
        /^\[/ {
            if (in_test && path == wanted && name != "") {
                print name
                found=1
                exit
            }
            in_test=($0 ~ /^\[\[test\]\][[:space:]]*$/)
            name=""
            path=""
            next
        }
        in_test && $0 ~ /^[[:space:]]*name[[:space:]]*=/ { name=value($0) }
        in_test && $0 ~ /^[[:space:]]*path[[:space:]]*=/ { path=value($0) }
        END {
            if (!found && in_test && path == wanted && name != "") print name
        }
    ' "$package_dir/Cargo.toml"
}

manifest_test_path_for_target() {
    local target="$1"
    [[ -f "$package_dir/Cargo.toml" ]] || return 1
    awk -v wanted="$target" '
        function value(line) {
            sub(/^[^\"]*\"/, "", line)
            sub(/\".*$/, "", line)
            return line
        }
        /^\[/ {
            if (in_test && name == wanted && path != "") {
                print path
                found=1
                exit
            }
            in_test=($0 ~ /^\[\[test\]\][[:space:]]*$/)
            name=""
            path=""
            next
        }
        in_test && $0 ~ /^[[:space:]]*name[[:space:]]*=/ { name=value($0) }
        in_test && $0 ~ /^[[:space:]]*path[[:space:]]*=/ { path=value($0) }
        END {
            if (!found && in_test && name == wanted && path != "") print path
        }
    ' "$package_dir/Cargo.toml"
}

cargo_test_target_exists() {
    local target="$1" manifest_path
    [[ -n "$target" ]] || return 1
    if "$autotests"; then
        [[ -f "$package_dir/tests/${target}.rs" || -f "$package_dir/tests/${target}/main.rs" ]] && return 0
    fi
    manifest_path="$(manifest_test_path_for_target "$target" || true)"
    [[ -n "$manifest_path" && -f "$package_dir/${manifest_path}" ]]
}

integration_suite_for() {
    local nested_path="$1" directory candidate suite target
    directory="${nested_path%%/*}"

    # GH #778: the nested path is often owned by the conventional top-level
    # integration target with the same stem (for example,
    # mcp_tools_test/task_tools/operations.rs belongs to mcp_tools_test.rs).
    # Resolve that filename before inspecting file contents so a fixture that
    # merely mentions the path cannot claim ownership.
    target="$(resolve_test_target_name "$directory")"
    for candidate in "$package_dir/tests/${directory}.rs" "$package_dir/tests/${directory}/main.rs"; do
        if [[ -f "$candidate" ]] && cargo_test_target_exists "$target"; then
            suite="$(manifest_test_target_for_path "$candidate" || true)"
            printf '%s\n' "${suite:-$directory}"
            return 0
        fi
    done

    # Some integration targets keep their root in a differently named file
    # and declare the nested module with `mod <directory>;` or an explicit
    # Rust path attribute. Only anchored declarations are ownership evidence;
    # arbitrary strings and comments are not.
    for candidate in "$package_dir"/tests/*.rs; do
        [[ -f "$candidate" ]] || continue
        if grep -Eq \
            "^[[:space:]]*mod[[:space:]]+${directory}[[:space:]]*;[[:space:]]*$" \
            "$candidate" \
            || grep -Eq \
            "^[[:space:]]*#\\[path[[:space:]]*=[[:space:]]*\"${directory}/[^\"[:space:]]+\"[[:space:]]*\\][[:space:]]*$" \
            "$candidate"; then
            suite="$(manifest_test_target_for_path "$candidate" || true)"
            suite="${suite:-$(basename "${candidate%.rs}")}"
            target="$(resolve_test_target_name "$suite")"
            if cargo_test_target_exists "$target"; then
                printf '%s\n' "$suite"
                return 0
            fi
        fi
    done
    # A nested module without a Cargo root is not an integration target. Do
    # not emit its directory name: Cargo would reject it as a phantom target.
}

add_required_test_target() {
    local suite="$1" target
    [[ -n "$suite" ]] || return 0
    contains_exact "$suite" "${required_test_suites[@]}" && return 0
    target="$(resolve_test_target_name "$suite")"
    cargo_test_target_exists "$target" || return 0
    required_test_suites+=("$suite")
    if ! contains_exact "$target" "${required_test_targets[@]}"; then
        required_test_targets+=("$target")
    fi
}

is_builtin_skill_or_agent_path() {
    local path="$1"
    [[ "$path" == cas-cli/src/builtins/skills/* \
        || "$path" == cas-cli/src/builtins/*/skills/* \
        || "$path" == cas-cli/src/builtins/agents/* \
        || "$path" == cas-cli/src/builtins/*/agents/* \
        || "$path" == cas-cli/src/builtins/jobs/* ]]
}

test_suite_for_path() {
    local test_path="$1" manifest_target
    manifest_target="$(manifest_test_target_for_path "$test_path" || true)"
    if [[ -n "$manifest_target" ]] && cargo_test_target_exists "$manifest_target"; then
        printf '%s\n' "$manifest_target"
        return 0
    fi
    local relative="${test_path#"$package_dir/tests/"}"
    case "$relative" in
        */*.rs)
            integration_suite_for "$relative"
            ;;
        *.rs)
            printf '%s\n' "${relative%.rs}"
            ;;
    esac
}

source_module_name_for() {
    local path="${1#"$package_dir/src/"}"
    path="${path%.rs}"
    if [[ "$path" == */mod ]]; then
        path="${path%/mod}"
    fi
    basename "$path"
}

source_module_path_for() {
    local path="${1#"$package_dir/src/"}"
    path="${path%.rs}"
    if [[ "$path" == */mod ]]; then
        path="${path%/mod}"
    fi
    printf '%s\n' "${path//\//::}"
}

collect_source_search_patterns() {
    # Integration tests normally consume a service through its public parent
    # API rather than importing the private source module. Explicit `use` /
    # path references remain useful evidence for modules that are public in a
    # crate, and source-path literals are accepted only as an anchored path
    # reference (not as arbitrary target-name text). Collect all changed source
    # paths before searching: close needs their union, not a per-path mapping.
    # Qualified-symbol patterns are already a subset of module::identifier;
    # repeating them only bloats the regex for modules with large public APIs.
    source_path_patterns+=("$1")
    source_module_patterns+=("$2")
}

builtin_catalog_path_for() {
    local relative="$1" skill
    case "$relative" in
        skills/*/*|agents/*.md)
            printf '%s\n' "$relative"
            ;;
        skills/*.md)
            skill="${relative#skills/}"
            skill="${skill%.md}"
            printf 'skills/%s/SKILL.md\n' "$skill"
            ;;
    esac
}

builtin_relative_path_for() {
    local path="${1#cas-cli/src/builtins/}"
    case "$path" in
        codex/*|grok/*)
            path="${path#*/}"
            ;;
    esac
    printf '%s\n' "$path"
}

discover_test_targets() {
    local mode="$1" test_paths test_path target search_status
    shift
    [[ $# -gt 0 ]] || return 0
    if test_paths="$(search_test_paths "$mode" "$@" 2>/dev/null)"; then
        :
    else
        search_status=$?
        if [[ "$search_status" -eq 1 ]]; then
            test_paths=''
        else
            printf 'SCOPED PROOF SURFACE: %s discovery failed (%s exit %s).\n' \
                "$mode" "$grep_backend" "$search_status" >&2
            exit 2
        fi
    fi
    while IFS= read -r test_path; do
        [[ -n "$test_path" ]] || continue
        target="$(test_suite_for_path "$test_path")"
        [[ -n "$target" ]] || continue
        add_required_test_target "$target"
    done <<<"$test_paths"
}

lib_filter_covers() {
    local module="$1" filter
    # An unfiltered --lib run covers every library module. A module filter must
    # occur in the module path, so every test in that module matches it. A
    # filter naming one test below the module cannot cover its siblings.
    [[ ${#filters[@]} -eq 0 ]] && return 0
    for filter in "${filters[@]}"; do
        [[ "$module" == *"$filter"* || "$filter" == *"::$module" ]] && return 0
    done
    return 1
}

skip_filter_excludes() {
    local required="$1" pattern
    # A skip can match the module path itself or name a test beneath it.
    for pattern in "${skip_filters[@]}"; do
        [[ "${required}::" == *"$pattern"* || "$pattern" == "${required}::"* ]] && return 0
    done
    return 1
}

integration_filter_covers() {
    local suite="$1" target="$2"
    if "$exact_filter"; then
        return 1
    fi
    if [[ "$suite" != "$target" ]]; then
        # Grouped suites put every test below the suite's Rust module name.
        contains_exact "${suite}::" "${filters[@]}"
    else
        # Preserve mixed cas library/standalone proofs. A grouped harness
        # requested as a whole has no common test-name prefix.
        "$legacy_mixed_proof" &&
            contains_exact "$target" "${test_targets[@]}" &&
            ! is_consolidated_target "$target"
    fi
}

discover_package_surface() {
    local path source_file module_path module target found_test_module candidate relative catalog_path
    local source_batch_offset module_alternation path_alternation
    local -a source_path_patterns=() source_module_patterns=() builtin_search_literals=()
    for path in "${changed_paths[@]}"; do
        case "$path" in
        "$package_dir"/src/*.rs)
            source_file="$repo_root/$path"
            if [[ ! -f "$source_file" ]]; then
                # A deleted module has no surviving filter. Exercise the
                # library that used to own it, including on cross-crate moves.
                unfiltered_lib_required=true
                continue
            fi
            module_path="$(source_module_path_for "$path")"
            found_test_module=false
            while IFS= read -r module; do
                [[ -z "$module" ]] && continue
                if [[ "$module_path" == lib ]]; then
                    required_lib_modules+=("$module")
                else
                    required_lib_modules+=("${module_path}::${module}")
                fi
                found_test_module=true
            done < <(sed -nE 's/^[[:space:]]*mod[[:space:]]+([[:alnum:]_]*tests)[[:space:]]*\{.*/\1/p' "$source_file")
            if ! "$found_test_module"; then
                required_lib_modules+=("$(source_module_name_for "$path")")
            fi
            collect_source_search_patterns "$path" "$module_path"
            ;;
        "$package_dir"/src/*)
            if [[ "$package_dir" != cas-cli ]]; then
                unfiltered_lib_required=true
            fi
            ;;
        "$package_dir"/tests/*)
            target="$(test_suite_for_path "$path")"
            add_required_test_target "$target"
            if [[ "$package_dir" != cas-cli ]] && ! cargo_test_target_exists "$(resolve_test_target_name "$target")"; then
                # Fixtures and removed test roots have no selectable binary.
                # Require the package's test suite in that case.
                all_tests_required=true
            fi
            ;;
        esac
    done

    for ((source_batch_offset = 0; source_batch_offset < ${#source_module_patterns[@]}; source_batch_offset += 200)); do
        # Bound each union so large deliveries stay within Git's regex compiler
        # limit. Small deliveries still use one search; discovered targets are
        # deduplicated across batches by add_required_test_target.
        printf -v module_alternation '%s|' "${source_module_patterns[@]:source_batch_offset:200}"
        printf -v path_alternation '%s|' "${source_path_patterns[@]:source_batch_offset:200}"
        module_alternation="(${module_alternation%|})"
        path_alternation="(${path_alternation%|})"
        discover_test_targets regex \
            "^[[:space:]]*(pub[[:space:]]+)?use[[:space:]].*${module_alternation}([[:space:];:{]|$)" \
            "^[[:space:]]*[^/].*([^[:alnum:]_]|^)${module_alternation}::[[:alnum:]_]" \
            "^[[:space:]]*[^/].*(include_str!|include_bytes!|Path|read_to_string).*${path_alternation}"
    done

    [[ "$package_dir" == cas-cli ]] || return 0

    # These guardrails are file-class contracts, not optional path discoveries:
    # an integration-test source must remain readable in nextest archives, and a
    # hook source must preserve the handler-level JSON schema contract.
    for path in "${changed_paths[@]}"; do
        case "$path" in
            cas-cli/tests/*)
                add_required_test_target builtin_archive_portability_test
                ;;
            crates/cas-hooks/src/*|cas-cli/src/cli/hook/*|.codex/hooks.json)
                add_required_test_target hook_schema
                ;;
        esac
    done

    # Builtin skills and agents ship through every harness catalog. Require the
    # catalog projection, tool-call compatibility and packaging tests, then discover
    # additional tests bound to a changed builtin asset. Search source and installed
    # catalog paths because packaging tests read both forms.
    for path in "${changed_paths[@]}"; do
        is_builtin_skill_or_agent_path "$path" || continue
        add_required_test_target builtin_flavor_drift_test
        add_required_test_target agent_definition_contract_test
        add_required_test_target factory_codex_skill_guardrails
        # The builtin_* family covers embedded catalog installation and packaging.
        # Retain the complete affected family when a shared builtin asset changes.
        case "$path" in
            */skills/*|*.md)
                for candidate in cas-cli/tests/builtin_*.rs; do
                    [[ -f "$candidate" ]] || continue
                    add_required_test_target "$(basename "${candidate%.rs}")"
                done
                ;;
        esac
        relative="$(builtin_relative_path_for "$path")"
        catalog_path="$(builtin_catalog_path_for "$relative")"
        builtin_search_literals+=("$path")
        [[ -n "$catalog_path" ]] || continue
        builtin_search_literals+=("$catalog_path")
    done

    discover_test_targets fixed "${builtin_search_literals[@]}"
}

package_dirs=()
for path in "${changed_paths[@]}"; do
    find_package_dir "$path"
    if [[ -n "$path_package_dir" ]] && ! contains_exact "$path_package_dir" "${package_dirs[@]}"; then
        package_dirs+=("$path_package_dir")
    fi
    # The cas-hooks handlers keep their JSON schema contract in cas-cli's hook_schema suite.
    if [[ "$path" == crates/cas-hooks/src/* ]] && ! contains_exact cas-cli "${package_dirs[@]}"; then
        package_dirs+=(cas-cli)
    fi
done

missing=()
proof_targets=()
resolved_packages=()
resolved_tests=()
emitted_lib_modules=()
resolve_lib=false
resolve_all_tests=false
resolve_unfiltered=false
full_test_run=false
if [[ ${#filters[@]} -eq 0 ]] && { "$tests_requested" || ! "$target_selection"; }; then
    full_test_run=true
fi
for package_dir in "${package_dirs[@]}"; do
    package_name=cas
    if [[ -f "$package_dir/Cargo.toml" ]]; then
        package_name="$(manifest_package_name "$package_dir/Cargo.toml")"
    fi
    if [[ "$package_dir" == cas-cli ]]; then
        # Older fixture checkouts may omit [package].
        package_name="${package_name:-cas}"
    elif [[ ! -f "$package_dir/Cargo.toml" || -z "$package_name" ]]; then
        printf "SCOPED PROOF SURFACE: cannot resolve the Cargo package for '%s'.\n" "$package_dir" >&2
        exit 2
    fi

    autotests=true
    consolidated_target_map=""
    # With auto-discovery disabled, use the explicit harness module aliases.
    if [[ -f "$package_dir/Cargo.toml" ]] && grep -Eq '^autotests[[:space:]]*=[[:space:]]*false' "$package_dir/Cargo.toml"; then
        autotests=false
        mapping_script="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/cas-test-targets.py"
        consolidated_target_map="$(python3 "$mapping_script" "$repo_root/$package_dir")"
    fi
    tracked_rust_test_paths=("$package_dir/tests/*.rs" "$package_dir/tests/**/*.rs")
    required_lib_modules=()
    required_test_suites=()
    required_test_targets=()
    unfiltered_lib_required=false
    all_tests_required=false
    discover_package_surface
    if [[ ${#required_lib_modules[@]} -eq 0 && ${#required_test_targets[@]} -eq 0 ]] \
        && ! "$unfiltered_lib_required" && ! "$all_tests_required"; then
        continue
    fi

    package_suffix=""
    receipt_prefix=""
    if [[ "$package_dir" != cas-cli ]]; then
        package_suffix=" in package '$package_name'"
        receipt_prefix="$package_name:"
    fi

    if "$resolve_targets"; then
        if [[ "$package_dir" != cas-cli || ${#package_dirs[@]} -gt 1 ]]; then
            resolved_packages+=(-p "$package_name")
            # Positional filters would narrow the other package's tests too.
            resolve_unfiltered=true
        fi
        if "$unfiltered_lib_required"; then
            resolve_unfiltered=true
        fi
        if "$all_tests_required"; then
            resolve_all_tests=true
        fi
        if [[ ${#required_lib_modules[@]} -gt 0 ]] || "$unfiltered_lib_required"; then
            resolve_lib=true
        fi
        for module in "${required_lib_modules[@]}"; do
            if ! contains_exact "$module" "${emitted_lib_modules[@]}"; then
                emitted_lib_modules+=("$module")
            fi
        done
        for target in "${required_test_targets[@]}"; do
            if is_consolidated_target "$target"; then
                # The library filters do not prove coverage of grouped suites.
                resolve_unfiltered=true
            fi
            if [[ "$package_dir" == cas-cli ]]; then
                resolved_tests+=(--test "$target")
            else
                # Retain cas-cli's legacy '--test <name>' tokens for the
                # close gate's cas-cli-only test inventory parser.
                resolved_tests+=("--test=$target")
            fi
        done
        continue
    fi

    if ! package_selected; then
        missing+=("package '$package_name'")
        continue
    fi
    if "$narrowing_expression"; then
        missing+=("package '$package_name' without a narrowing filter expression")
        continue
    fi
    for required in "${required_lib_modules[@]}" "${required_test_suites[@]}" "${required_test_targets[@]}"; do
        if skip_filter_excludes "$required"; then
            missing+=("coverage for '$required'$package_suffix (matched by --skip)")
            continue 2
        fi
    done
    if "$unfiltered_lib_required"; then
        if ! "$full_test_run" && { ! "$lib_requested" || [[ ${#filters[@]} -gt 0 ]]; }; then
            missing+=("unfiltered library tests for package '$package_name'")
        fi
        proof_targets+=("lib:${receipt_prefix}*")
    fi
    for module in "${required_lib_modules[@]}"; do
        if ! "$full_test_run" && { ! "$lib_requested" || ! lib_filter_covers "$module"; }; then
            missing+=("library module '$module'$package_suffix")
        fi
        proof_targets+=("lib:${receipt_prefix}${module}")
    done
    if "$all_tests_required"; then
        if ! "$full_test_run" || [[ ${#skip_filters[@]} -gt 0 ]]; then
            missing+=("full test suite for package '$package_name'")
        fi
        proof_targets+=("test:${receipt_prefix}*")
    fi
    for target in "${required_test_targets[@]}"; do
        if "$target_selection" && ! "$tests_requested" && ! contains_exact "$target" "${test_targets[@]}"; then
            missing+=("integration target '$target'$package_suffix")
        fi
        proof_targets+=("test:${receipt_prefix}${target}")
    done
    if [[ ${#filters[@]} -gt 0 ]]; then
        legacy_mixed_proof=false
        if [[ "$package_dir" == cas-cli && ${#required_lib_modules[@]} -gt 0 ]] && "$lib_requested"; then
            legacy_mixed_proof=true
        fi
        for suite in "${required_test_suites[@]}"; do
            target="$(resolve_test_target_name "$suite")"
            if ! integration_filter_covers "$suite" "$target"; then
                if [[ "$suite" == "$target" ]]; then
                    missing+=("unfiltered integration target '$target'$package_suffix")
                else
                    missing+=("integration suite '$suite' from target '$target'$package_suffix")
                fi
            fi
        done
    fi
done

if "$resolve_targets"; then
    printf 'SCOPED_PROOF_TARGET_ARGS:'
    if [[ ${#resolved_packages[@]} -gt 0 ]]; then
        printf ' %s' "${resolved_packages[@]}"
    fi
    if "$resolve_all_tests"; then
        printf ' --tests'
    elif "$resolve_lib"; then
        printf ' --lib'
        if ! "$resolve_unfiltered"; then
            printf ' %s' "${emitted_lib_modules[@]}"
        fi
    fi
    if [[ ${#resolved_tests[@]} -gt 0 ]]; then
        printf ' %s' "${resolved_tests[@]}"
    fi
    printf '\n'
    exit 0
fi

if [[ ${#missing[@]} -eq 0 ]]; then
    echo "SCOPED PROOF SURFACE: covered committed diff from ${base_ref} ($(git rev-parse --short "$merge_base"))."
    if [[ ${#proof_targets[@]} -eq 0 ]]; then
        proof_targets+=(none)
    fi
    # head= lets the close gate accept this receipt for the exact tip it
    # proves even when the gate derives a different base (cas-a9a1).
    (IFS=,; echo "SCOPED_PROOF: targets=${proof_targets[*]} result=PASS base=${merge_base} head=$(git rev-parse HEAD)")
    exit 0
fi

echo "SCOPED PROOF INCOMPLETE: diff ${base_ref}@$(git rev-parse --short "$merge_base") is not covered." >&2
for item in "${missing[@]}"; do
    echo "  - missing ${item}" >&2
done
printf 'Run scripts/run-scoped-tests.sh --proof' >&2
printf ' %q' "${requested_args[@]}" >&2
printf '\n' >&2
exit 1
