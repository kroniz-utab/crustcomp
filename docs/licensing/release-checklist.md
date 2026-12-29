# Release checklist

Tick before merging the promotion pull request into `stable`: that merge publishes. The built archive is the `release` artifact of that pull request's CI run.

- [ ] Download the built artifact and look inside: the official Apache-2.0 `LICENSE`, `NOTICE` and the third-party licence texts are there
- [ ] Every Plugin archive holds `LICENSE`, `NOTICE` (when the project has one) and `THIRD-PARTY-LICENSES.txt`
- [ ] The licence gate is green
- [ ] `PROVENANCE.md` has no open "rewrite planned" row for code that ships
- [ ] Marketplace catalog digests match the artifacts
- [ ] The version and the changelog are right
- [ ] The release notes of a Plugin say what a node on an earlier nightly must do ([versioning](../agents/versioning.md#plugins-a-node-on-an-earlier-nightly))
- [ ] A maintainer approved the release
