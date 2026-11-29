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

# The default build must stay at six dependencies, one binary. --all-features
# exercises the optional `web` shell too, so both surfaces are covered.
msrv:
	@cargo +1.88 check --locked --all-targets
	@cargo +1.88 check --locked --all-targets --all-features

# Supply-chain, spelling and docs gates. All three are also in CI.
deny:
	@cargo deny check

typos:
	@typos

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

.PHONY: build fmt clippy test msrv deny typos check cov changes release
