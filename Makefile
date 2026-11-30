# Single entry point for every quality gate.
# Inspired by Tyr Chen's rust-lib-template; kept deliberately small so a
# contributor can run the exact same checks CI runs without memorising flags.

build:
	@cargo build --locked

# Fast local loop.
fmt:
	@cargo fmt --all -- --check

clippy:
	@cargo clippy --locked --all-targets --all-features -- -D warnings

test:
	@cargo test --locked --all-features

# The default build must stay at seven dependencies, one binary. --all-features
# exercises the optional `web` shell too, so both surfaces are covered.
msrv:
	@cargo +1.88 check --locked --all-targets
	@cargo +1.88 check --locked --all-targets --all-features

# Supply-chain, spelling and docs gates. All three are also in CI.
deny:
	@cargo deny check

typos:
	@typos

# Mutation testing: break the source on purpose and require the test set to
# notice. This is the machine version of the manual "remove the fix and watch
# the counterexample fail" check — applied to every mutant instead of the one
# you happened to think of.
#
# --all-features is mandatory: without it every mutant in the optional `web`
# module is reported as survived only because the module is not compiled.
JOBS ?= 8
MUTANTS_BASE ?= origin/master

mutants:
	@cargo mutants --all-features --jobs $(JOBS)

# Scope to the lines a branch changed. This is the PR gate: new code has to be
# covered by a test that can actually fail.
mutants-diff:
	@mkdir -p target
	@git diff $(MUTANTS_BASE)...HEAD > target/mutants.diff
	@cargo mutants --all-features --in-diff target/mutants.diff

# Everything a PR must pass. Run this before pushing.
check: fmt clippy test msrv deny typos
	@echo "all checks passed"

cov:
	@cargo llvm-cov nextest --all-features --lcov --output-path coverage/lcov.info

# Generate release notes from conventional commits. CHANGELOG.md is
# hand-curated (Keep a Changelog) and is deliberately NOT overwritten.
changes:
	@git cliff --latest --output CHANGES.md

release: check
	@cargo release tag --execute
	@$(MAKE) changes
	@cargo release push --execute

.PHONY: build fmt clippy test msrv deny typos mutants mutants-diff check cov changes release
