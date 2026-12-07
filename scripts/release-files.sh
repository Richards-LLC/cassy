#!/usr/bin/env bash
# The one rule for which paths a release commit may change (cas-89b7).
# release.sh carries and stages only these, and check-release-pr-admission.sh
# admits only these, so a cut can never ship a file admission then refuses.
#
# Source this file; it defines one function and never exits.

# 0 when <path> belongs in the release commit that cuts <version>. Manifest and
# lockfile version bumps are not decided here: admission also reads their lines.
# A release report names the version it reports, so only the cut's own report
# rides the cut; an earlier version's report is archived by its own PR.
release_file_for_version() {
    case "$1" in
        CHANGELOG.md | changelog.d/* | docs/PRODUCT_OVERVIEW.md | docs/product-overview.d/* | docs/release-notes/* \
            | docs/qa/journeys.yaml | docs/qa/bug-families/* | .claude/CODEMAP.md | hub-web/dist/*) return 0 ;;
        docs/release-reports/v"$2".*) return 0 ;;
    esac
    return 1
}
