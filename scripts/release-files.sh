#!/usr/bin/env bash
# Source this file; it defines one function and never exits.

# release_file_for_version <path> <version>: 0 when <path> may ride the release
# commit that cuts <version>, else 1.
release_file_for_version() {
    case "$1" in
        CHANGELOG.md | changelog.d/* | docs/PRODUCT_OVERVIEW.md | docs/product-overview.d/* | docs/release-notes/* \
            | docs/qa/journeys.yaml | docs/qa/bug-families/* | .claude/CODEMAP.md | hub-web/dist/*) return 0 ;;
        docs/release-reports/v"$2".*) return 0 ;;
    esac
    return 1
}
