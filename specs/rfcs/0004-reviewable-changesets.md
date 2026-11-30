# RFC 0004: reviewable policy changesets

- **Status**: Accepted
- **Date**: 2026-11-30
- **Supersedes**: nothing
- **Related**: RFC 0003 (policy as code), RFC 0002 (mutation-tested quality)

## Problem

RFC 0003 made the audit judgement a committed artifact and gave it a content
address. It left one hole, and it is the hole that opens the moment a second
person has to approve a change.

**A reviewer was asked to reconstruct the change by hand.** The question on a
policy pull request is not "what text changed" but "does this make the audit
catch more or less", and a text diff actively misleads on that question:

- `rules` entries are *overrides*. Adding `"invalid-network": "error"` when the
  validator already treats it as an error changes nothing, and looks like a
  tightening. Deleting `"invalid-network": "warning"` restores the error and is a
  tightening, and looks like a deletion.
- `networks` is an **allowlist**. Adding a chain widens what passes unremarked —
  the opposite of what "added" suggests. An empty list means "every network",
  so `[] → ["eip155:2424"]` narrows the audit, and `["eip155:2424"] → []`
  removes it entirely while looking like a cleanup.
- Re-indenting, reordering keys, reordering the list and renaming the file all
  show up as edits and none of them decide anything.

So a reviewer either read two documents carefully on every change — which does
not survive the third change — or skimmed and approved, which is the same as
not reviewing at all.

**Nothing bound a run to the revision that was reviewed.** The digest existed
and was printed, but a caller could supply any policy file. A policy edited
after approval judged the ledger under rules nobody had seen, and every artifact
looked consistent while doing it.

## Decision

**A policy change is computed by the tool, and it is the unit of approval.**

`policy diff <before> <after>` compares the two documents by *effective* rules
rather than stated ones — a stated rule, or the built-in severity from
`validate::KNOWN_CODES` when the document says nothing — and prints:

```
changeset sha256:d04a848b3f6e3698…      ← identity of the change
from      sha256:b82ed6988ece02e1…      ← identity of the policy in force
to        sha256:c95e3e143cc3afdf…      ← identity of the proposal
verdict   mixed  (4 change(s), 3 loosening)

  networks  + eip155:1  (looser)
  rule      duplicate-nonce         error (built-in) -> off  (looser)
  rule      invalid-payer           warning (built-in) -> error  (tighter)
  gate      fail-on error   -> none  (looser)
```

Four properties are the whole point:

1. **Direction, computed.** Every change carries `tightens` or `weakens`;
   `verdict` folds them into `unchanged | tightens | weakens | mixed`.
2. **The asymmetry is enforced, not advised.** `policy diff` exits `3` when
   anything loosens. Automation may tighten an audit without asking; it may
   never loosen one. "A human approves loosening" becomes a status code a
   pipeline can branch on instead of a convention.
3. **Semantic comparison.** Reformatting, key order, list order and file name
   produce no change at all; restating the built-in severity produces no change;
   a deleted rule produces the change it actually is.
4. **An identity for the change, separate from the identity of the artifacts.**
   The `changeset` id hashes the change list only, so the same delta reached
   from a reformatted file is the same id. Re-running a pipeline cannot mint a
   second approval request that competes with the first.

The missing half — pinning the artifact — is a flag, not a second artifact:
`--expect-digest <sha256:…>` on `validate`, `duplicates`, `report` and
`reconcile` refuses to run unless the loaded policy is exactly that revision
(exit `2`, both digests printed). A changeset says *this loosening was
approved*; the digest says *and it was applied to this file*.

## Exit codes

`policy diff` reuses `3`, the existing "gate failed" status, because it means
the same thing: this run must not proceed without a human. The full contract
stays `0` ok / `1` runtime failure / `2` usage / `3` gate.

- No change at all → `0`. A reviewer is not asked to look at whitespace.
- Every change tightens → `0`.
- Any change loosens (including `mixed`) → `3`.

A stale or absent pin is `2`, not `3`: a flag that cannot be honoured is a
caller bug, and confusing it with "the ledger is dirty" would alert on the
wrong thing.

## Rejected alternatives

- **`git diff` on the JSON, reviewed by eye.** The failure above. Every
  formatting-only change becomes a review, so reviewers learn to skim, and the
  two inversions (overrides, allowlists) are exactly the cases where skimming
  costs money.
- **Make the changeset id cover the two full digests.** Then a re-indented file
  produces a new id for an identical change: two approval requests for one
  decision, and the second is stale the moment the first is approved. The
  article-level lesson generalises: *exclude context from the identity of a
  change, pin the artifact separately.*
- **A `--require-tightening` flag on `validate`.** It would answer a different
  question at the wrong time: the interesting question is asked in a pull
  request, before the policy is in force, not on each ledger run afterwards.
- **Auto-approving `mixed` changes because they contain a tightening.** A
  change that adds one network and silences one rule nets out to nothing and is
  not safe: the new network is still unremarked from that moment on.

## Verification

- 20 unit tests in `changeset`: the two text-diff inversions, all four allowlist
  shapes, gate direction, count/verdict invariants, and change-identity
  invariance under reformatting, key order, list order and file name.
- 8 integration tests in `tests/policy.rs`: `0` for a reformat, `0` for a
  tightening, `3` for a loosening (with the stderr reason), the JSON shape, the
  same changeset id across file names, and `--expect-digest` behaviour —
  including a loop over all four judging commands, so a future command that
  loads `--policy` without going through the resolver fails this test rather
  than silently accepting an unreviewed revision.
- The registry test in `validate.rs` compares codes *and* built-in severities
  against what `validate_all` actually emits, because a wrong severity there
  would make the diff call a loosening a tightening.
- Mutation testing over the changed lines (132 mutants): 116 caught, 16
  unviable, **0 survived**. It found four things worth recording:
  - the text of both allowlist transitions (`any -> allowlist of N`,
    `allowlist of N -> any`) was never asserted, so those two match arms could
    be deleted and the reviewer would be shown a bare list of additions or
    removals — the exact misreading this RFC exists to prevent;
  - the error message's `known codes:` list was never asserted *as a list*. The
    test checked `contains("zero-amount")` while the rejected code was
    `zero-amounts`, so an empty list passed. It now splits on `known codes:` and
    requires every registered code to appear;
  - two `>` comparisons (`rank(new) > rank(old)`, `new > old`) were equivalent
    mutants: a preceding `old != new` guard made `>=` indistinguishable, and no
    test could ever have killed them. Rather than document them as unavoidable,
    both were rewritten around `Ord::cmp` with an `Equal` arm that *is*
    reachable — one comparison now decides both "did it move" and "which way",
    so the two can no longer disagree, and swapping the arms is caught.
