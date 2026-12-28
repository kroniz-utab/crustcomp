# Independent implementation

How to rewrite code whose origin is a problem. This process strengthens the record of how the new code was made. It is not a clean-room certificate.

## Roles

| Role | May see | Does |
| :--- | :--- | :--- |
| Specification author | everything, including the old code and upstream source | writes the specification |
| Implementer | only the specification and what it lists, starting in a fresh context | writes the new code and tests |
| Independent reviewer | everything | checks the specification and the result |

One person or AI context holds one role per rewrite.

## What the implementer may receive

- Public specifications and standards
- The API contract the new code must keep
- Acceptance criteria
- Synthetic test data
- Performance needs

## What the implementer must not receive

- Upstream copyleft source
- The old implementation
- Research notes or audit reports that describe either of them

Give the implementer a workspace in which the old code is removed, and no access to git history or published copies of it.

## What to record in the pull request

- The specification, or a link to it
- Who held each role, including AI model names
- Every source the implementer received or looked up
- Where the test data comes from
- The reviewer's result, including what was not checked

Then update the row in `PROVENANCE.md`.
