# Per-task independent QA pass (retired)

Parking a delivery no longer opens a QA round, and neither merge nor close waits
for one. Journeys are walked once, at the release batch ([batch QA](batch-qa.md)).

What stays:

- `verification action=qa_status|qa_record|qa_reconcile` read and finish rounds
  that already exist.
- `verification action=qa_waive` records the exact-tip waiver that the visual
  evidence gate ([evidence close gate](evidence-close-gate.md)) and the
  production batch walk accept.
- Raw GitHub merges still refuse red or pending PR checks, and a merge into
  the production branch still needs the exact-candidate batch receipt.
- The opt-in commit status below, for a round recorded on a head.

### GitHub required check

With `qa.github_status = true`, Cassy publishes the commit status
`cassy/independent-qa` on each delivered head through `gh api` from the
delivery's checkout. The status is:

| Round | Status |
| --- | --- |
| open (pending or claimed) | `pending` |
| passed | `success` |
| waived by the supervisor | `success`, with the waiver reason as the description |
| rejected, or timed out | `failure` |
| delivery needs no independent QA | `success` ("not required") |

Publishing runs in the background with a time limit, so it never delays a
park, verdict or waiver. A publication that fails leaves the check missing
or pending, which GitHub treats as not mergeable, so a failure errs toward
blocking.

To enforce it:

1. Enable publishing: `cas config set qa.github_status true`. The
   supervisor's `gh` needs commit-status write access (`repo:status`, or
   the fine-grained "Commit statuses: write").
2. Require the context on the integration branch, for example staging:

   ```sh
   gh api -X PUT repos/OWNER/REPO/branches/staging/protection \
     -F required_status_checks[strict]=false \
     -f 'required_status_checks[contexts][]=cassy/independent-qa' \
     -F enforce_admins=true -F required_pull_request_reviews=null \
     -F restrictions=null
   ```

   This call replaces the branch's existing protection. Merge the new
   context into any existing rules, or add it in the repository settings
   under Branches or Rules.
3. Pull requests that do not come from factory deliveries also need the
   context, or they can never merge. Either set it on those PRs by hand, or
   add a workflow that marks non-factory heads as not requiring the check:

   ```yaml
   # .github/workflows/cassy-qa-gate.yml
   on: pull_request
   permissions: { statuses: write }
   jobs:
     non-factory:
       runs-on: ubuntu-latest
       steps:
         - if: ${{ !startsWith(github.head_ref, 'factory/') }}
           run: >
             gh api -X POST repos/${{ github.repository }}/statuses/${{ github.event.pull_request.head.sha }}
             -f state=success -f context=cassy/independent-qa
             -f description="Not a factory delivery"
           env: { GH_TOKEN: "${{ github.token }}" }
   ```

   Use a step-level condition, as above, not a job-level `if:`. A skipped
   job produces no status, and the factory PRs must carry only Cassy's.
