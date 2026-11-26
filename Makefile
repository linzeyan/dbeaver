# Build, test, and benchmark targets.
#
# Two build systems are involved: cargo for the core, SwiftPM for the macOS
# front-end. The front-end links the Rust staticlib, so its targets depend on
# the corresponding cargo build — never invoke `swift build` directly or you may
# link a stale library.

SHELL := /bin/bash
.DEFAULT_GOAL := help

APP_DIR   := apps/macos
APP_BIN   := $(APP_DIR)/.build/release/DbClient
APP_DEBUG := $(APP_DIR)/.build/debug/DbClient

# SwiftPM emits a bare executable, which macOS hands to Terminal instead of
# launching as an application. The shippable artefact is the bundle assembled by
# `make package`, not $(APP_BIN).
#
# Running the bundle's inner executable directly gives full bundle context —
# `Bundle.main` resolves from the executable's path — while keeping stdout on
# the terminal and LaunchServices out of the way. That is what the screenshot
# tooling wants: the artefact users get, without the launch indirection.
APP_BUNDLE     := dist/DbClient.app
APP_BUNDLE_BIN := $(APP_BUNDLE)/Contents/MacOS/DbClient

# swift-format ships inside the Xcode toolchain and is not on PATH, so the
# `command -v` test this replaced never found it: `make fmt` printed a note and
# exited 0 for as long as there have been Swift sources, and none of them were
# ever formatted. A quality gate that silently does nothing is worse than no
# gate, because it reports success — hence the fallback, and hence a missing
# formatter being an error rather than a note.
SWIFT_FORMAT := $(shell command -v swift-format 2>/dev/null || xcrun --find swift-format 2>/dev/null)
SWIFT_FORMAT_MISSING := swift-format not found on PATH or in the Xcode toolchain (xcrun --find swift-format)

# What each test server is called, which port it is published on, which image it
# comes from and what its password is. Read from .env rather than written here,
# because `docker compose` reads that same file to start the containers: a port
# is published by one tool and checked by another, and a number written down
# twice is a number that will one day disagree with itself.
include .env

# Under target/ because it is generated, disposable and already ignored.
PGTLS_CERTS := $(CURDIR)/target/pgtls
# Exported so the tests read the CA from where this put it, rather than from a
# path compiled into them. Their fallback is relative to their own crate, which
# is the same file until `target/` is shared between git worktrees — then a
# cached test binary names the worktree it was built in, and that worktree may
# be gone.
export PGTLS_CA := $(PGTLS_CERTS)/ca.crt

# Where `db-up-ssh` writes the SSH fixture's host keys, exported for the same
# reason as PGTLS_CA above: the tests read the file from where the Makefile put
# it, rather than from a path compiled into them.
export SSH_KNOWN_HOSTS := $(CURDIR)/target/ssh/known_hosts
# Where `db-up-ssh` generates the fixture's key pairs, exported for the same
# reason. Three of them, because the three answers a key can produce need three
# different keys to produce them: one the server knows, one behind a passphrase,
# and one nobody has authorised.
export SSH_KEY_DIR := $(CURDIR)/target/ssh
# Two ssh-agents of the fixture's own, exported for the same reason again. Not
# the developer's own agent: these tests assert which key opened the tunnel, and
# a real agent holds keys this fixture has never heard of — against one of those
# the check would pass without the fixture's key being involved at all. The
# second one is deliberately left empty, because "your agent is holding nothing"
# is its own answer and a build that reported it as the server saying no would
# send somebody to the bastion to fix something on this side of it.
export SSH_AGENT_SOCK := $(CURDIR)/target/ssh/agent.sock
export SSH_EMPTY_AGENT_SOCK := $(CURDIR)/target/ssh/agent-empty.sock

# How every target that launches the app reaches that database. The application
# has no built-in connection: without --conn it opens the connection form and
# waits for someone to type into it, which no script can do. Derived from
# PG_PORT rather than written out again, so moving the port moves this too.
#
# A URL rather than a libpq keyword string: the scheme is how the core picks a
# driver, and there is deliberately no fallback for a string that names none.
PG_CONN := postgres://bench:bench@127.0.0.1:$(PG_PORT)/bench

# What every `db-check-*` target asks with, on top of whatever it already asked.
#
# The existing checks answer whether the server has finished starting, and most
# of them answer it from inside the container. That is worth knowing and it is
# not what a test needs to know: a client running in the container never crosses
# the port forward, so a gate built only on it reports a healthy server while
# every test fails to reach one. `nc -z` has the opposite problem — Docker's
# forwarder accepts the connection itself, so it succeeds whether or not
# anything is behind it.
#
# `dbcheck` opens the database through the same registry the application uses
# and then makes a round trip, from this process on this machine. Both halves
# stay: keeping the readiness check means "not started yet" and "started, but
# you cannot get to it from here" arrive as different failures.
#
# Ten seconds, which is more than a ready server needs and is not the number
# being defended against. On macOS the first connection a fresh process makes to
# a Docker-forwarded port costs seconds — measured at about four here, against
# well under a millisecond for every connection after it — so a limit chosen for
# how fast a ready database answers would be a limit that fires on the forwarder
# instead, and the gate would fail on a server that is fine.
#
# `?=` so CI can hand this an already-built binary. `cargo run` is what a
# developer wants — it rebuilds when the registry changed underneath it — and it
# was also the last thing in the integration jobs that needed a compiler once
# those started running their tests out of a prebuilt archive. Left as it was,
# `db-up-mssql`'s readiness loop alone spent ten minutes compiling this before
# the first connection attempt.
DBCHECK ?= cargo run -q -p dbengine --bin dbcheck --
DBCHECK_TIMEOUT := 10

# One URL per server, beside the port it is built from. Written here rather than
# in each target so that the address a gate checks and the address the tests use
# have one place to disagree, and so moving a port moves both.
#
# These are the strings the registry parses.
PG_URL         := $(PG_CONN)
PGTLS_URL      := postgres://bench:bench@127.0.0.1:$(PGTLS_PORT)/bench?sslmode=require
MONGO_URL      := mongodb://127.0.0.1:$(MONGO_PORT)
REDIS_URL      := redis://127.0.0.1:$(REDIS_PORT)/0
MQTT_URL       := mqtt://127.0.0.1:$(MQTT_PORT)
KAFKA_URL      := kafka://127.0.0.1:$(KAFKA_PORT)
NATS_URL       := nats://127.0.0.1:$(NATS_PORT)
# The password is percent-encoded because it holds a `!`; which database it
# names is explained where it is checked. Here rather than written out at each
# use, now that starting this server and checking it both need it: two copies of
# a login string are two places for it to drift.
MSSQL_URL      := sqlserver://sa:Str0ng%21Passw0rd@127.0.0.1:$(MSSQL_PORT)/master?TrustServerCertificate=true

TOOLS := tools
BASELINE := $(TOOLS)/baseline

.PHONY: help
help: ## Show available targets
	@awk 'BEGIN {FS = ":.*##"; printf "\nTargets:\n"} \
		/^[a-zA-Z_-]+:.*?##/ { printf "  \033[36m%-18s\033[0m %s\n", $$1, $$2 } \
		/^##@/ { printf "\n\033[1m%s\033[0m\n", substr($$0, 5) }' $(MAKEFILE_LIST)
	@echo

##@ Build

# SwiftPM does not treat the Rust staticlib as an input of its own: it relinks
# when a Swift source changes, and not when the library does. So a core that
# changed under an unchanged front-end links into nothing — the binary stays as
# it was, and every check run against it reports on the core before the change.
#
# Not theoretical. The window could not open a Redis connection for as long as no
# Swift file had changed since the driver was added: `make release` rebuilt the
# library, SwiftPM linked nothing, and the binary went on carrying a registry
# that had never heard of the scheme. Deleting the product when the library
# changes is what makes these two targets mean what they say.
#
# "Changes" cannot be read off a timestamp. Cargo keeps one artifact per profile
# fingerprint and swaps a cached one back into `target/` when a profile knob
# moves — restoring its original mtime with it, in 0.2s. So flipping `lto` and
# flipping it back leaves a library that is *older* than the product but was not
# what the product was linked against, and `-nt` answers "no relink needed" while
# the app still carries the other profile's code. That misread produced a whole
# round of size measurements attributed to the wrong profile.
#
# Recorded identity instead of ordering, so a swap in either time direction is
# caught. Size and mtime together name which cached artifact is in place; inode
# cannot, because cargo writes a fresh one on every swap even when restoring a
# library it has already built.
DBFFI_ID = stat -f '%z:%m' $(1) 2>/dev/null
RELINK   = [ -e $(1) ] && [ "$$($(call DBFFI_ID,$(2)))" = "$$(cat $(1).dbffi 2>/dev/null)" ] || rm -f $(1)
# Written only after SwiftPM returns, so a failed link leaves no claim that the
# product matches the library.
STAMP    = $(call DBFFI_ID,$(2)) > $(1).dbffi

.PHONY: build
build: ## Debug build of core and app
	cargo build
	@$(call RELINK,$(APP_DEBUG),target/debug/libdbffi.a)
	RUST_PROFILE=debug swift build --package-path $(APP_DIR) -c debug
	@$(call STAMP,$(APP_DEBUG),target/debug/libdbffi.a)

.PHONY: release
release: ## Release build of core and app
	cargo build --release
	@$(call RELINK,$(APP_BIN),target/release/libdbffi.a)
	swift build --package-path $(APP_DIR) -c release
	@$(call STAMP,$(APP_BIN),target/release/libdbffi.a)
	@echo "binary: $(APP_BIN)  (run 'make package' for the launchable .app)"

.PHONY: core
core: ## Release build of the Rust core only
	cargo build --release

.PHONY: icon
icon: ## Regenerate the app icon from tools/make-icon.swift
	swift $(TOOLS)/make-icon.swift $(APP_DIR)/Resources/AppIcon.icns

.PHONY: package
package: release ## Bundle + code-sign dist/DbClient.app (ad-hoc; CODESIGN_IDENTITY=... for Developer ID)
	bash $(APP_DIR)/scripts/package.sh

.PHONY: run
run: package ## Build and launch the app
	open "$(APP_BUNDLE)"

.PHONY: run-console
run-console: release ## Launch the raw binary, keeping stdout in the terminal
	./$(APP_BIN)

##@ Test

.PHONY: test
test: ## Unit tests (no database required)
	cargo test --workspace

# How every integration target below runs its tests.
#
# `cargo nextest` rather than `cargo test`, for one property `cargo test` does
# not have: it can compile the test binaries once and hand them around. CI
# builds an archive in its gate job and the six container jobs run out of that,
# instead of each of them repeating the same twenty minutes of compilation —
# which, measured, was most of what those jobs were doing. Redis, whose
# container is ready in a second, still spent twenty-one minutes compiling.
#
# One command either way. A developer's shell sets no UNPACKED and nextest
# builds from source, as `cargo test` did; CI unpacks the archive once per job
# and points this at what came out. Which tests run, and in what order, is
# written once — here and in the targets below — rather than once for the
# machine and once for the person.
#
# Unpacked once, and not handed `--archive-file` per command: nextest extracts
# the whole archive every time it is given one, and `test-mssql` issues three
# commands. That was 778 files unpacked three times, two minutes of a job whose
# tests take seconds.
#
# `--no-fail-fast` because nextest stops the whole run at the first failure and
# `cargo test` did not: it finished the binary it was in and reported every
# failure in it. On a suite that cannot be reproduced without the container that
# produced it, hearing about one of five failures is being told to push again
# four more times.
#
# One behaviour does change, and it is worth knowing about. `cargo test -p a -p
# b` ran a's binaries and then b's; nextest puts everything it selected into one
# pool and spreads it across the cores. Inside a binary that was already true —
# what is new is that a driver's own suite and the FFI's conformance suite now
# reach the same server at the same time. Checked before the switch rather than
# after: the two create no table in common, and the pair that share a database
# do not touch each other's schemas.
UNPACKED ?=

# `cargo-nextest` when it is on PATH, and the cargo subcommand otherwise.
# Reaching it through cargo means reaching it through the rustup shim, which
# reads rust-toolchain.toml and downloads an entire toolchain — in a job whose
# whole point is that it never invokes rustc. Ten container jobs were each
# paying for that. A developer without the bare binary on PATH gets the
# subcommand, which needs cargo anyway because it is going to build.
NEXTEST_BIN := $(shell command -v cargo-nextest 2>/dev/null || echo cargo)

NEXTEST = $(NEXTEST_BIN) nextest run --no-fail-fast $(if $(UNPACKED),\
	--binaries-metadata $(UNPACKED)/target/nextest/binaries-metadata.json \
	--cargo-metadata $(UNPACKED)/target/nextest/cargo-metadata.json \
	--workspace-remap $(CURDIR) --target-dir-remap $(UNPACKED)/target,--workspace)

# `--workspace`, and not the package list of whichever target will run out of
# this: cargo resolves features over the packages it is given, so an archive
# built per target would be a different compilation of the same crates and the
# jobs would share nothing. It is also what makes this archive answer for every
# target below at once.
NEXTEST_ARCHIVE := target/nextest/archive.tar.zst

.PHONY: test-archive
test-archive: ## Compile every test binary once, into an archive the integration targets can run from
	@mkdir -p $(dir $(NEXTEST_ARCHIVE))
	cargo nextest archive --workspace --archive-file $(NEXTEST_ARCHIVE)

.PHONY: test-unpack
test-unpack: ## Unpack a test archive once: make test-unpack UNPACKED=dir [ARCHIVE=file]
	@test -n "$(UNPACKED)" || { echo "test-unpack needs UNPACKED=<dir>"; exit 1; }
	rm -rf $(UNPACKED) && mkdir -p $(UNPACKED)
	tar --use-compress-program=unzstd -xf $(or $(ARCHIVE),$(NEXTEST_ARCHIVE)) -C $(UNPACKED)
	@echo "unpacked: $(UNPACKED)  (run 'make test-postgres UNPACKED=$(UNPACKED)')"

# Both compatible-MySQL servers are prerequisites, because the suite behind this
# target runs their tests whether or not they are listed here — an unlisted
# server does not make `make test-integration` cheaper, it only makes the failure
# arrive as a connection refused from inside a test instead of as a line naming
# the target that fixes it. StarRocks earns its place on the same measurement:
# under a minute to become ready, and about as much memory as MySQL. Its image is
# five gigabytes, which is a download to do once rather than a cost per run.
.PHONY: test-integration
test-integration: db-check db-check-compatible db-check-mongo db-check-mysql db-check-mssql db-check-tidb db-check-starrocks db-check-redis ## Tests requiring a database server
	$(NEXTEST) --run-ignored=only

# The same suite, split by which server has to be up. CI runs these as separate
# jobs rather than running the target above: twelve servers on one runner is about
# fourteen gigabytes of images and more memory than StarRocks and SQL Server will
# share, and a runner that dies of that reports a failure that names nothing.
#
# `test-integration` stays the definition of what integration coverage is, and
# these eight are a partition of it — a new crate with `#[ignore]`d tests is
# picked up by `--workspace` above and has to be added to one of these by hand.
#
# Two crates hold tests for more than one database and are split further. `dbddl`
# has a test file per database, so `binary_id` names its share exactly. The
# contract suite is one binary holding a subject per database, so that one is
# split by test name — `test(=...)`, an equality match, because the
# compatibility subjects carry the driver's name as well as their own and a
# substring filter on `mysql` would pull TiDB and StarRocks into a job where
# neither server is running.
#
# Three containers rather than two. `package(=driver-postgres)` selects every
# ignored test in that crate, and five of them are the TLS ones, which want a
# second PostgreSQL on a second port — so the job that runs this has to start
# it, and the check below is what says so in one line instead of five refused
# connections.
#
# The exclusions are not tidiness. `package(=dbffi)` sweeps every target in that
# package (and `package(=dbengine)` holds the two registry tests that open a
# connection through a bastion or straight to PostgreSQL), and three of its tests open a connection through an SSH server — one
# this target has no reason to start, and one `test-tunnel` does start.
#
# Listed one by one, having been tried as a filter on `bastion` in between. That
# catches `without_a_bastion_the_string_is_dialled_as_written`, which is named
# for the bastion it does *not* use and needs only PostgreSQL — so the pattern
# quietly stopped running a test this target is exactly the right place for.
# Of the two ways this can go wrong, the silent one is worse: a fourth SSH test
# added here fails this job loudly and gets added to the list, and a test that
# stops running says nothing at all.
#
# The fourth exclusion is the same sweep catching a different server: the
# conformance test for a connection with no dialect needs Redis, which this job
# has no reason to start. `test-redis` runs it by name, which is where it
# belongs.
#
# `test(...)` without `=` matches on substring, which is what `--skip` did
# before it, so each line still names one test and excludes exactly that one.
# In a variable rather than in the recipe because a filterset is one shell word:
# a backslash inside the quotes would reach nextest as a backslash, and the four
# would have to be written on one line to be written at all.
#
# The parentheses around the union in the recipe are load bearing. `-` binds as
# tightly as `and` and `+` does not, so without them the whole list subtracts
# from `package(=dbtransfer)` alone — which is not where any of these four
# tests live, so all four would run, against servers this target does not start.
# That is exactly the silent failure the paragraph above is about, and it is
# what a filterset can do that `--skip` could not.
POSTGRES_ELSEWHERE = \
	- test(a_connection_opened_through_a_bastion_still_answers) \
	- test(a_driver_opens_on_a_host_only_the_bastion_can_reach) \
	- test(a_bastion_with_no_secret_at_all_asks_the_agent) \
	- test(a_connection_with_no_dialect_still_edits_rows_where_its_driver_writes_them)

.PHONY: test-postgres
test-postgres: db-check db-check-compatible db-check-pgtls ## Integration tests behind PostgreSQL and the servers read through its driver
	$(NEXTEST) --run-ignored=only \
		-E '(package(=driver-postgres) + package(=dbffi) + package(=dbengine) + package(=dbtransfer)) $(POSTGRES_ELSEWHERE)'
	$(NEXTEST) --run-ignored=only -E 'binary_id(=dbddl::postgres)'
	$(NEXTEST) --run-ignored=only -E 'binary_id(=dbconn::contract) and (test(=postgres_satisfies_the_contract) + test(=cockroachdb_reads_and_writes_through_the_postgres_driver) + test(=greptimedb_reads_data_through_the_postgres_driver))'

.PHONY: test-mysql
test-mysql: db-check-mysql db-check-tidb db-check-starrocks db-check-singlestore ## Integration tests behind MySQL and the servers read through its driver
	$(NEXTEST) --run-ignored=only -E 'package(=driver-mysql)'
	$(NEXTEST) --run-ignored=only -E 'binary_id(=dbddl::mysql)'
	$(NEXTEST) --run-ignored=only -E 'binary_id(=dbconn::contract) and (test(=mysql_satisfies_the_contract) + test(=tidb_reads_and_writes_through_the_mysql_driver) + test(=starrocks_reads_and_writes_through_the_mysql_driver) + test(=singlestore_reads_and_writes_through_the_mysql_driver))'

.PHONY: test-mssql
test-mssql: db-check-mssql ## Integration tests behind SQL Server
	$(NEXTEST) --run-ignored=only -E 'package(=driver-mssql)'
	$(NEXTEST) --run-ignored=only -E 'binary_id(=dbddl::mssql)'
	$(NEXTEST) --run-ignored=only -E 'binary_id(=dbconn::contract) and test(=mssql_satisfies_the_contract)'

.PHONY: test-mongodb
test-mongodb: db-check-mongo ## Integration tests behind MongoDB
	$(NEXTEST) --run-ignored=only -E 'package(=driver-mongodb)'
	$(NEXTEST) --run-ignored=only -E 'binary_id(=dbconn::contract) and test(=mongodb_satisfies_the_contract)'

# No `dbddl` line: Redis has no DDL to generate. Its container is the cheapest
# of the lot, so this job is the one to add a second small server to if another
# ever needs a home.
.PHONY: test-mqtt
test-mqtt: db-check-mqtt ## Integration tests behind the MQTT broker
	MQTT_PORT=$(MQTT_PORT) $(NEXTEST) --run-ignored=only -E 'package(=driver-mqtt)'

.PHONY: test-kafka
test-kafka: db-check-kafka ## Integration tests behind Kafka
	KAFKA_PORT=$(KAFKA_PORT) $(NEXTEST) --run-ignored=only -E 'package(=driver-kafka)'

.PHONY: test-nats
test-nats: db-check-nats ## Integration tests behind NATS (with JetStream)
	NATS_PORT=$(NATS_PORT) $(NEXTEST) --run-ignored=only -E 'package(=driver-nats)'

.PHONY: test-redis
test-redis: db-check-redis ## Integration tests behind Redis
	$(NEXTEST) --run-ignored=only -E 'package(=driver-redis)'
	$(NEXTEST) --run-ignored=only -E 'binary_id(=dbconn::contract) and test(=redis_satisfies_the_contract)'
	# The FFI's only connection without a dialect, which is the one that shows
	# db_edit_sql_json taking its other branch.
	$(NEXTEST) --run-ignored=only -E 'binary_id(=dbffi::conformance) and test(=a_connection_with_no_dialect_still_edits_rows_where_its_driver_writes_them)'

# The SQL statement splitter's checks live behind a flag on the app binary
# rather than in a test target: Package.swift declares one executable target and
# it links the Rust staticlib, so a test target would have to reproduce that
# link. Kept out of `check`, which is a cargo-only gate that builds no Swift, and
# in `test-all`, because a check nothing runs is not a check.
.PHONY: test-swift
test-swift: release ## Swift-side checks, run inside the app binary
	./$(APP_BIN) --verify-splitter
	./$(APP_BIN) --verify-script-run
	./$(APP_BIN) --verify-connection
	./$(APP_BIN) --verify-completion
	./$(APP_BIN) --verify-transaction
	./$(APP_BIN) --verify-editing
	./$(APP_BIN) --verify-clipboard
	./$(APP_BIN) --verify-goto
	./$(APP_BIN) --verify-favorites
	./$(APP_BIN) --verify-record
	./$(APP_BIN) --verify-value
	./$(APP_BIN) --verify-browse-state
	./$(APP_BIN) --verify-browse-restore
	./$(APP_BIN) --verify-metadata
	./$(APP_BIN) --verify-schema-metadata
	./$(APP_BIN) --verify-nested
	./$(APP_BIN) --verify-column-values
	./$(APP_BIN) --verify-import
	./$(APP_BIN) --verify-fk-nav
	./$(APP_BIN) --verify-grid-find
	./$(APP_BIN) --verify-processes
	./$(APP_BIN) --verify-variables
	./$(APP_BIN) --verify-login-info
	./$(APP_BIN) --verify-relation-change
	./$(APP_BIN) --verify-database-change
	./$(APP_BIN) --verify-new-table
	./$(APP_BIN) --verify-column-change
	./$(APP_BIN) --verify-index-change
	./$(APP_BIN) --verify-constraint-change
	./$(APP_BIN) --verify-session-restore
	./$(APP_BIN) --verify-preferences
	./$(APP_BIN) --verify-accessibility
	./$(APP_BIN) --verify-quitting
	./$(APP_BIN) --verify-connection-form
	./$(APP_BIN) --verify-history
	./$(APP_BIN) --verify-progressive
	./$(APP_BIN) --verify-filter-rows
	./$(APP_BIN) --verify-query-history
	./$(APP_BIN) --verify-query-buffers
	./$(APP_BIN) --verify-driver-badge
	./$(APP_BIN) --verify-sidebar
	./$(APP_BIN) --verify-navigator-groups
	./$(APP_BIN) --verify-editor-typing
	./$(APP_BIN) --verify-find-bar
	./$(APP_BIN) --verify-keep-alive
	./$(APP_BIN) --verify-editor-theme
	./$(APP_BIN) --verify-theme
	./$(APP_BIN) --verify-plan
	./$(APP_BIN) --verify-diff
	./$(APP_BIN) --verify-schema-diagram
	./$(APP_BIN) --verify-mcp

# What a front end that is not Swift finds when it uses this core, asked on the
# machine that is here rather than on a runner eight minutes away.
#
# `dbffi.h` is hand written and nothing else compares it against the library it
# describes: the Rust conformance harness calls the functions from Rust and never
# reads the header, and the macOS app reads it through a modulemap for the part
# Swift happens to use. This compiles against it, so every struct offset is
# decided from the header, and then reads a result back and checks the values.
# It is not a Windows-only check even though Windows is why it exists — a header
# that has drifted is wrong here too, and here it is five seconds to find out.
#
# The frameworks are the ones the Rust side pulls in on this platform, so this
# says nothing about what Windows will need — CI asks rustc for that list rather
# than keeping one.
.PHONY: ffi-check
ffi-check: release ## Use the C surface from C++, the way a non-Swift front end would
	clang++ -std=c++17 -Wall -Wextra -Werror \
		-I $(APP_DIR)/Sources/CDbFfi/include \
		apps/windows/ffi-check/main.cpp -o target/ffi-check \
		-L target/release -ldbffi \
		-framework AppKit -framework Security -framework SystemConfiguration
	./target/ffi-check

# The settings checked against a live window rather than as rules on their own.
# Separate from `test-swift`, which is the set of checks that need no server:
# this one browses a real relation and presses Save, because which side of a
# switch a behaviour sits on is the mistake that compiles, passes every unit
# check, and is invisible until somebody loses a row.
#
# PostgreSQL specifically, and not because that is the container that happens to
# be up: a row of nothing but defaults needs a table whose primary key has a
# default, and `serial` is how the fixture gets one.
# The one claim about the plan that `--verify-plan` cannot make. That suite is
# rules about a document already in hand; this is the path a run takes — ⌥⌘E
# sends the menu's own item, the statement goes out with the words the product
# was asked for, and the step the pane draws comes back carrying a tree. A build
# that stopped attaching it would pass every check and quietly show the rows.
#
# `generate_series` rather than a fixture: the statement has to plan to more than
# one step, and a join of two of those does without needing a table to exist.
.PHONY: test-plan
test-plan: release db-check ## Prove a run that asked for a plan comes back with a tree
	./$(APP_BIN) --plan-probe --conn "$(PG_CONN)" --tab query \
		--sql "SELECT g, h FROM generate_series(1, 10) g JOIN generate_series(1, 10) h ON g = h"

.PHONY: test-preferences
test-preferences: release db-check ## Drive each setting both ways through the window
	./$(APP_BIN) --preferences --conn "$(PG_CONN)" --relation prefs_probe

# The two history call sites checked against a live window, for the reason
# `test-preferences` is: `--verify-query-history` pins the store's rules and can
# say nothing about whether a browse or a Save reaches it. This one browses a
# table it made, deletes a row from it, and prints the list after each.
#
# `--history-store` because a probe has no business writing into the history the
# user's own windows share.
.PHONY: test-history
test-history: release db-check ## Prove a browse and a Save reach the statement history
	./$(APP_BIN) --history-probe --conn "$(PG_CONN)" --relation history_probe \
		--history-store dev.dbclient.historyprobe

# The only proof that a window can hold two connections at once. The `--verify-*`
# suites ask what can be asked without a server, which reaches the rules deciding
# whether a second tab appears and stops there: two live handles is the claim,
# and a claim about handles needs a server holding them.
.PHONY: test-sessions
test-sessions: release db-check ## Prove two connections in one window do not touch each other
	./$(APP_BIN) --sessions-probe --conn "$(PG_CONN)" \
		--history-store dev.dbclient.sessionsprobe

# A transfer needs two live connections, so it needs a server for the reason
# `test-sessions` does — and one more: what the polled handle buys over the old
# blocking call is a count between batches and a Stop that lands mid-flight, and
# neither of those exists against a source small enough to cross in one fetch.
# The probe builds a table of 20,000 rows, moves it, and moves it again with
# Stop pressed.
.PHONY: test-transfer
test-transfer: release db-check ## Move a table between two connections, then stop one part way
	./$(APP_BIN) --transfer-probe --conn "$(PG_CONN)" \
		--history-store dev.dbclient.transferprobe

.PHONY: test-import
test-import: release db-check ## Read a large file into a table, then stop one part way
	./$(APP_BIN) --import-probe --conn "$(PG_CONN)" \
		--history-store dev.dbclient.importprobe

# The one MCP coverage that involves a socket. `--verify-mcp` holds the rules
# as pure functions — parser, router, walls, dispatcher — and a fake data
# source, so the listener, the read loop and the connections the server opens
# for itself are exactly what it cannot see. No container: the fixture is a
# SQLite file the script writes, which is also what keeps a credential store
# out of the middle of a check about the wire.
.PHONY: test-mcp
test-mcp: ## Talk to the MCP server over a real socket (Slint app)
	cargo build -q -p dbclient-desktop
	bash $(TOOLS)/mcp-smoke.sh ./target/debug/dbclient $(or $(PORT),8791)

.PHONY: test-mcp-swift
test-mcp-swift: release ## Talk to the MCP server over a real socket (Swift app; until Phase 25)
	bash $(TOOLS)/mcp-smoke.sh ./$(APP_BIN) $(or $(PORT),8791)

.PHONY: test-all
test-all: test test-integration test-swift ffi-check test-plan test-preferences test-history test-sessions test-transfer test-import test-mcp ## Every test

##@ Desktop

.PHONY: desktop
desktop: ## Debug build of the Slint app
	cargo build -p dbclient-desktop

.PHONY: desktop-release
desktop-release: ## Release build of the Slint app (target/release/dbclient)
	cargo build --release -p dbclient-desktop

.PHONY: desktop-package
desktop-package: desktop-release ## Bundle + code-sign dist/DbClient.app from the Slint binary (ad-hoc; CODESIGN_IDENTITY=... for Developer ID)
	bash apps/desktop/scripts/package.sh

.PHONY: desktop-run-app
desktop-run-app: desktop-package ## Build, bundle and launch dist/DbClient.app (Slint)
	open dist/DbClient.app

.PHONY: desktop-run
desktop-run: ## Launch the Slint app
	cargo run -p dbclient-desktop

# Not part of `check`: CI's Linux runners have no display to open a window on.
.PHONY: desktop-smoke
desktop-smoke: ## Open the Slint window (fresh: no session restore), close it after 1.5 s, fail on panic
	cargo run -q -p dbclient-desktop -- --smoke --fresh

# Connects, loads the databases, the schemas and the first schema's relations the way the
# sidebar does, with no window, and prints `schemas=<n> relations=<n>`. `db-check` first, so
# a database that is not up fails as that and not as a refused connection from the probe.
.PHONY: desktop-probe-nav
desktop-probe-nav: db-check ## Load the navigator tree headless from $(PG_CONN) and print the counts
	cargo run -q -p dbclient-desktop -- --probe-navigator "$(PG_CONN)"

# Software renderer, no window and no display: safe on CI and under test runs.
# SHOT is the output path; SHOT_ARGS adds `--size WxH` and/or `--appearance light|dark`.
SHOT ?= target/desktop-shot.png
.PHONY: desktop-shot
desktop-shot: ## Render the Slint window off-screen to $(SHOT) (PNG)
	cargo run -q -p dbclient-desktop -- --screenshot $(SHOT) $(SHOT_ARGS)

# Every `--screenshot-scenario` (apps/desktop/src/scenarios.rs `NAMES`) in light and dark, as
# `<scenario>-<light|dark>.png` in $(SHOTS). One process per image: Slint's platform is installed once.
SHOTS ?= target/shots
SHOT_SCENARIOS := empty-state two-connections connections navigator-grid filter pager-first pager-middle pager-size-menu pager-empty edits save-preview query query-picker query-error plan structure value-pane history history-object create-table import-preview schema-diff quickopen quit-question readonly tabs-marks tabs-many tabs-list tabs-same-name script-results settings-general settings-connections settings-grid settings-editor settings-sidebar settings-mcp about
# Each of these reads where its server is from an environment variable (SHOT_MONGO=127.0.0.1:57017) and
# is skipped, with the reason printed, when that is unset.
SHOT_SERVER_SCENARIOS := mongo-documents redis-keys elastic-documents broker-mqtt etcd-watch processes routine
.PHONY: desktop-shots
desktop-shots: ## Render every screenshot scenario, light and dark, into $(SHOTS)
	cargo build -q -p dbclient-desktop
	@mkdir -p "$(SHOTS)"
	@set -e; for s in $(SHOT_SCENARIOS); do for a in light dark; do \
	  target/debug/dbclient --screenshot "$(SHOTS)/$$s-$$a.png" --screenshot-scenario $$s --appearance $$a; \
	done; done
	@echo "desktop-shots: $$(ls $(SHOTS)/*.png | wc -l | tr -d ' ') images in $(SHOTS)"

.PHONY: desktop-shots-servers
desktop-shots-servers: ## Screenshot the server scenarios; set SHOT_MONGO SHOT_REDIS SHOT_ELASTIC SHOT_MQTT SHOT_ETCD SHOT_PG (or SHOT_MYSQL) to host:port, unset ones are skipped
	cargo build -q -p dbclient-desktop
	@mkdir -p "$(SHOTS)"
	@set -e; for s in $(SHOT_SERVER_SCENARIOS); do for a in light dark; do \
	  target/debug/dbclient --screenshot "$(SHOTS)/$$s-$$a.png" --screenshot-scenario $$s --appearance $$a; \
	done; done

##@ Quality

.PHONY: fmt
fmt: ## Format Rust and Swift sources
	cargo fmt --all
	@test -n "$(SWIFT_FORMAT)" || { echo "$(SWIFT_FORMAT_MISSING)"; exit 1; }
	$(SWIFT_FORMAT) format -i -r $(APP_DIR)/Sources

.PHONY: fmt-check
fmt-check: ## Verify formatting without modifying files
	cargo fmt --all -- --check
	@test -n "$(SWIFT_FORMAT)" || { echo "$(SWIFT_FORMAT_MISSING)"; exit 1; }
	@fail=0; for f in $$(find $(APP_DIR)/Sources -name '*.swift'); do \
		$(SWIFT_FORMAT) format "$$f" | diff -q - "$$f" >/dev/null \
			|| { echo "needs formatting: $$f"; fail=1; }; \
	done; test $$fail -eq 0

.PHONY: lint
lint: ## Clippy with warnings denied
	cargo clippy --workspace --all-targets -- -D warnings

.PHONY: check
check: fmt-check lint test ## Everything CI should enforce

##@ Benchmark database

.PHONY: db-up
db-up: ## Start the benchmark PostgreSQL container
	@docker compose up -d pg
# Three minutes, and the container's own log if it runs out. A minute is enough
# on a warm laptop and is not enough on a cold CI runner doing initdb against a
# shared disk — and when it ran out, all that reached the log was `pg_isready`'s
# exit code 2 under a `make` that said "exit code 2". The timeout has to name
# itself, because the alternative is reading tea leaves from a number.
	@echo "waiting for postgres..."
	@for i in $$(seq 1 180); do \
		if docker exec $(PG_CONTAINER) pg_isready -U bench -d bench 2>/dev/null; then exit 0; fi; \
		sleep 1; \
	done; \
	echo "postgres never accepted connections; its last words were:" >&2; \
	docker logs --tail 30 $(PG_CONTAINER) >&2; \
	exit 1

.PHONY: db-down
db-down: ## Stop and remove the benchmark container
	-docker rm -f $(PG_CONTAINER)

.PHONY: db-seed
db-seed: db-up ## Create the 1M-row benchmark table
	$(TOOLS)/seed-bench-db.sh

.PHONY: db-up-pgtls
db-up-pgtls: ## Start the TLS-only PostgreSQL container
	@$(TOOLS)/make-pgtls-certs.sh $(PGTLS_CERTS)
# The certificates are generated first because the container copies them in as
# it starts and will not come up without them — which is also why this target,
# rather than `docker compose up -d pgtls`, is the way to start it.
	@docker compose up -d pgtls
	@echo "waiting for the TLS postgres..."
	@for i in $$(seq 1 180); do \
		if docker exec $(PGTLS_CONTAINER) pg_isready -U bench -d bench 2>/dev/null; then exit 0; fi; \
		sleep 1; \
	done; \
	echo "the TLS postgres never accepted connections; its last words were:" >&2; \
	docker logs --tail 30 $(PGTLS_CONTAINER) >&2; \
	exit 1

.PHONY: db-down-pgtls
db-down-pgtls: ## Stop and remove the TLS container, and its certificates
	-docker rm -f $(PGTLS_CONTAINER)
	-rm -rf $(PGTLS_CERTS)

.PHONY: test-pgtls
test-pgtls: db-up-pgtls ## Run the PostgreSQL TLS tests against that container
	$(NEXTEST) --run-ignored=all -E 'binary_id(=driver-postgres::tls)'

.PHONY: test-tunnel
# Both crates, because the tunnel is only half tested by the crate that opens
# one: what the FFI adds is keeping it alive for as long as the connection, and
# that is visible only from the entry point the application actually calls.
test-tunnel: db-up-ssh db-up ## Run the SSH tunnel tests against that container
	$(NEXTEST) --run-ignored=all -E 'package(=dbtunnel)'
# `SSH_AUTH_SOCK` pointed at the fixture's agent, because the FFI reads it: the
# connection form has no field for which agent, so `db_connect` asks the one
# this process was started under. Left alone, that is the developer's own — and
# their agent's keys are ones this fixture's server has never been told about,
# so the check would fail on a machine where everything works.
	SSH_AUTH_SOCK=$(SSH_AGENT_SOCK) $(NEXTEST) --run-ignored=all -E '(package(=dbffi) + package(=dbengine)) and kind(lib)'

.PHONY: db-up-mongo
db-up-mongo: ## Start the MongoDB test container
	@docker compose up -d mongo
	@echo "waiting for mongodb..."
	@for i in $$(seq 1 60); do \
		docker exec $(MONGO_CONTAINER) mongosh --quiet --eval 'db.runCommand({ping:1})' \
			>/dev/null 2>&1 && break; \
		sleep 1; \
	done
	@docker exec $(MONGO_CONTAINER) mongosh --quiet --eval 'db.runCommand({ping:1}).ok'

.PHONY: db-down-mongo
db-down-mongo: ## Stop and remove the MongoDB test container
	-docker rm -f $(MONGO_CONTAINER)

.PHONY: db-up-mqtt
db-up-mqtt: ## Start the Mosquitto (MQTT) test container
	@docker compose up -d mqtt
	@$(DBCHECK) "$(MQTT_URL)" 30

.PHONY: db-down-mqtt
db-down-mqtt: ## Stop and remove the MQTT container
	-docker rm -f $(MQTT_CONTAINER)

.PHONY: db-up-kafka
db-up-kafka: ## Start the Kafka (KRaft, single node) test container
	@docker compose up -d kafka
	@$(DBCHECK) "$(KAFKA_URL)" 90

.PHONY: db-down-kafka
db-down-kafka: ## Stop and remove the Kafka container
	-docker rm -f $(KAFKA_CONTAINER)

.PHONY: db-check-kafka
db-check-kafka: ## Fail unless the Kafka test container is reachable
	@$(DBCHECK) "$(KAFKA_URL)" $(DBCHECK_TIMEOUT) \
		|| { echo "kafka not running; run 'make db-up-kafka'"; exit 1; }

.PHONY: db-up-nats
db-up-nats: ## Start the NATS (JetStream) test container
	@docker compose up -d nats
	@$(DBCHECK) "$(NATS_URL)" 30

.PHONY: db-down-nats
db-down-nats: ## Stop and remove the NATS container
	-docker rm -f $(NATS_CONTAINER)

.PHONY: db-check-nats
db-check-nats: ## Fail unless the NATS test container is reachable
	@$(DBCHECK) "$(NATS_URL)" $(DBCHECK_TIMEOUT) \
		|| { echo "nats not running; run 'make db-up-nats'"; exit 1; }

.PHONY: db-check-mqtt
db-check-mqtt: ## Fail unless the MQTT test container is reachable
	@$(DBCHECK) "$(MQTT_URL)" $(DBCHECK_TIMEOUT) \
		|| { echo "mqtt not running; run 'make db-up-mqtt'"; exit 1; }

.PHONY: db-up-redis
db-up-redis: ## Start the Redis test container
	@docker compose up -d redis
	@echo "waiting for redis..."
	@for i in $$(seq 1 60); do \
		docker exec $(REDIS_CONTAINER) redis-cli ping \
			>/dev/null 2>&1 && break; \
		sleep 1; \
	done
	@docker exec $(REDIS_CONTAINER) redis-cli ping

.PHONY: db-down-redis
db-down-redis: ## Stop and remove the Redis test container
	-docker rm -f $(REDIS_CONTAINER)

.PHONY: db-check-redis
db-check-redis: ## Fail unless the Redis test container is reachable
	@docker exec $(REDIS_CONTAINER) redis-cli ping \
		>/dev/null 2>&1 \
		|| { echo "redis not running; run 'make db-up-redis'"; exit 1; }
	@$(DBCHECK) "$(REDIS_URL)" $(DBCHECK_TIMEOUT)

.PHONY: db-up-compatible
db-up-compatible: ## Start the PostgreSQL-compatible databases (CockroachDB, GreptimeDB)
	@docker compose up -d cockroach greptime
# `break` where the other targets fail: running out of patience here left the
# recipe returning success with nothing listening, so the miss surfaced later as
# `db-check-compatible` telling someone to run the target they had just run.
	@echo "waiting for the compatible databases..."
	@for i in $$(seq 1 180); do \
		if nc -z 127.0.0.1 $(COCKROACH_PORT) >/dev/null 2>&1 \
			&& nc -z 127.0.0.1 $(GREPTIME_PORT) >/dev/null 2>&1; then exit 0; fi; \
		sleep 1; \
	done; \
	echo "cockroachdb or greptimedb never opened its port; their last words were:" >&2; \
	docker logs --tail 30 $(COCKROACH_CONTAINER) >&2; \
	docker logs --tail 30 $(GREPTIME_CONTAINER) >&2; \
	exit 1

.PHONY: db-down-compatible
db-down-compatible: ## Stop and remove the PostgreSQL-compatible containers
	-docker rm -f $(COCKROACH_CONTAINER) $(GREPTIME_CONTAINER)

# Missing until now, which made these two the one pair whose absence reached the
# suite as a connection refused from inside a test rather than as the line that
# names the target to run — the failure mode the comment on `test-integration`
# says the checks exist to prevent.
.PHONY: db-check-compatible
db-check-compatible: ## Fail unless the PostgreSQL-compatible containers are reachable
	@nc -z 127.0.0.1 $(COCKROACH_PORT) >/dev/null 2>&1 \
		|| { echo "cockroachdb not running; run 'make db-up-compatible'"; exit 1; }
	@nc -z 127.0.0.1 $(GREPTIME_PORT) >/dev/null 2>&1 \
		|| { echo "greptimedb not running; run 'make db-up-compatible'"; exit 1; }
	@$(DBCHECK) "postgres://root@127.0.0.1:$(COCKROACH_PORT)/defaultdb" $(DBCHECK_TIMEOUT)
	@$(DBCHECK) "postgres://greptime@127.0.0.1:$(GREPTIME_PORT)/public" $(DBCHECK_TIMEOUT)

.PHONY: db-up-tidb
db-up-tidb: ## Start the TiDB test container
	@docker compose up -d tidb
	@echo "waiting for tidb..."
	@for i in $$(seq 1 60); do \
		nc -z 127.0.0.1 $(TIDB_PORT) >/dev/null 2>&1 && break; \
		sleep 1; \
	done

.PHONY: db-down-tidb
db-down-tidb: ## Stop and remove the TiDB test container
	-docker rm -f $(TIDB_CONTAINER)

.PHONY: db-check-tidb
db-check-tidb: ## Fail unless the TiDB test container is reachable
	@nc -z 127.0.0.1 $(TIDB_PORT) >/dev/null 2>&1 \
		|| { echo "tidb not running; run 'make db-up-tidb'"; exit 1; }
	@$(DBCHECK) "mysql://root@127.0.0.1:$(TIDB_PORT)/" $(DBCHECK_TIMEOUT)

# StarRocks brings up a frontend and a backend inside one container and will not
# answer until both have registered with each other. Measured here: ready about
# eight seconds after `docker start`, and about fifty on the first run of a fresh
# container, when five gigabytes of image are still being read off disk. The
# budget is ten minutes anyway, because the number that matters is the one on the
# slowest machine that will ever run this and it is not this one.
#
# The poll is a real login rather than `nc` because the MySQL port opens well
# before the cluster will answer a query: a port check reports ready and the
# first statement then fails.
.PHONY: db-up-starrocks
db-up-starrocks: ## Start the StarRocks test container
	@docker compose up -d starrocks
	@echo "waiting for starrocks (a minute or so on a cold start)..."
# Waited for by asking whether a backend has registered, not with `SELECT 1`.
# The frontend answers that constant on its own, well before any backend has
# reported in, so the old loop returned on a cluster that would refuse the first
# real statement with `Backend node not found ... alive: false`.
#
# It only started failing when the tests stopped compiling in the job. Twenty
# minutes of rustc was the wait this loop was missing, and taking the
# compilation out of the container jobs took the wait with it — which is what a
# readiness check that answers the wrong question looks like when nothing is
# slow enough to hide it any more.
	@for i in $$(seq 1 300); do \
		docker exec $(STARROCKS_CONTAINER) \
			mysql -h 127.0.0.1 -P 9030 -u root -e 'SHOW BACKENDS' 2>/dev/null \
			| grep -q true && break; \
		sleep 2; \
	done
	@docker exec $(STARROCKS_CONTAINER) \
		mysql -h 127.0.0.1 -P 9030 -u root -e 'SHOW BACKENDS' 2>/dev/null \
		| grep -q true \
		&& echo "starrocks ready" \
		|| { echo "starrocks has no live backend; its frontend answers but nothing can run" >&2; \
		     docker exec $(STARROCKS_CONTAINER) \
		       mysql -h 127.0.0.1 -P 9030 -u root -e 'SHOW BACKENDS' >&2; exit 1; }

.PHONY: db-down-starrocks
db-down-starrocks: ## Stop and remove the StarRocks test container
	-docker rm -f $(STARROCKS_CONTAINER)

.PHONY: db-check-starrocks
db-check-starrocks: ## Fail unless the StarRocks test container is reachable
	@docker exec $(STARROCKS_CONTAINER) \
		mysql -h 127.0.0.1 -P 9030 -u root -e 'SELECT 1' >/dev/null 2>&1 \
		|| { echo "starrocks not running; run 'make db-up-starrocks'"; exit 1; }
	@$(DBCHECK) "mysql://root@127.0.0.1:$(STARROCKS_PORT)/" $(DBCHECK_TIMEOUT)

.PHONY: db-up-singlestore
db-up-singlestore: ## Start the SingleStore test container (service is commented out in docker-compose.yml)
	@docker compose up -d singlestore
	@echo "waiting for singlestore..."
	@for i in $$(seq 1 120); do \
		nc -z 127.0.0.1 $(SINGLESTORE_PORT) >/dev/null 2>&1 && break; \
		sleep 2; \
	done

.PHONY: db-check-singlestore
db-check-singlestore: ## Fail unless the SingleStore test container is reachable
	@nc -z 127.0.0.1 $(SINGLESTORE_PORT) >/dev/null 2>&1 \
		|| { echo "singlestore not running; run 'make db-up-singlestore'"; exit 1; }
	@$(DBCHECK) "singlestore://root:$(SINGLESTORE_PASSWORD)@127.0.0.1:$(SINGLESTORE_PORT)/" $(DBCHECK_TIMEOUT)

.PHONY: db-up-elastic
db-up-elastic: ## Start the Elasticsearch test container
	@docker compose up -d elasticsearch
	@echo "waiting for elasticsearch..."
	@for i in $$(seq 1 90); do \
		curl -fs http://127.0.0.1:$(ELASTIC_PORT)/_cluster/health?wait_for_status=yellow\&timeout=1s >/dev/null 2>&1 && break; \
		sleep 2; \
	done

.PHONY: db-down-elastic
db-down-elastic: ## Stop and remove the Elasticsearch test container
	-docker rm -f $(ELASTIC_CONTAINER)

.PHONY: db-check-elastic
db-check-elastic: ## Fail unless the Elasticsearch test container is reachable
	@curl -fs http://127.0.0.1:$(ELASTIC_PORT)/ >/dev/null 2>&1 \
		|| { echo "elasticsearch not running; run 'make db-up-elastic'"; exit 1; }
	@$(DBCHECK) "elasticsearch://127.0.0.1:$(ELASTIC_PORT)/" $(DBCHECK_TIMEOUT)

.PHONY: test-elastic
test-elastic: db-check-elastic ## Integration tests behind Elasticsearch
	$(NEXTEST) --run-ignored=only -E 'package(=driver-elasticsearch) + package(=dbhttp)'
	$(NEXTEST) --run-ignored=only -E 'binary_id(=dbconn::contract) and test(=elasticsearch_satisfies_the_contract)'

.PHONY: db-up-mysql
db-up-mysql: ## Start the MySQL test container
	@docker compose up -d mysql
	@echo "waiting for mysql..."
	@for i in $$(seq 1 60); do \
		docker exec $(MYSQL_CONTAINER) mysqladmin ping -uroot -ptest --silent \
			>/dev/null 2>&1 && break; \
		sleep 1; \
	done

.PHONY: db-down-mysql
db-down-mysql: ## Stop and remove the MySQL test container
	-docker rm -f $(MYSQL_CONTAINER)

.PHONY: db-check-mysql
db-check-mysql: ## Fail unless the MySQL test container is reachable
	@docker exec $(MYSQL_CONTAINER) mysqladmin ping -uroot -ptest --silent >/dev/null 2>&1 \
		|| { echo "mysql not running; run 'make db-up-mysql'"; exit 1; }
# No database named, as in `db-check-tidb`. `bench` is created by the driver's
# own integration test, so asking for it here made the gate assert a fixture as
# well as a server — and since `test-mysql` depends on this gate, a container
# that had never run the test could never run it.
	@$(DBCHECK) "mysql://root:test@127.0.0.1:$(MYSQL_PORT)/" $(DBCHECK_TIMEOUT)

.PHONY: db-up-mssql
db-up-mssql: ## Start the SQL Server test container
	@docker compose up -d mssql
	@echo "waiting for sql server (emulated; this takes a while)..."
# Waited for by logging in rather than with `nc -z`, for the reason `db-up-ssh`
# gives at greater length: SQL Server listens a long time before it will accept
# `sa`, so a port that answers is not a server that is up. What the `-z` loop
# bought was a `db-check-mssql` failing with `Login failed for user 'sa'` against
# a container that was half a minute from being fine — a message that reads like
# a wrong password, on the one server here whose password has to be spelled
# twice.
	@for i in $$(seq 1 180); do \
		$(DBCHECK) "$(MSSQL_URL)" $(DBCHECK_TIMEOUT) >/dev/null 2>&1 && break; \
		sleep 1; \
	done

.PHONY: db-down-mssql
db-down-mssql: ## Stop and remove the SQL Server test container
	-docker rm -f $(MSSQL_CONTAINER)

.PHONY: db-check-mssql
db-check-mssql: ## Fail unless the SQL Server test container is reachable
	@nc -z 127.0.0.1 $(MSSQL_PORT) >/dev/null 2>&1 \
		|| { echo "sql server not running; run 'make db-up-mssql'"; exit 1; }
	# `TrustServerCertificate` because the image signs its own certificate with
	# one nothing here has a reason to trust — the same parameter the contract
	# suite connects with, for the same reason.
# `master` rather than `dbclient_contract`, which the contract suite creates:
# see the note on `db-check-mysql`. Reaching for it on a fresh container did not
# even fail clearly — the missing database surfaced as a TDS read error.
	@$(DBCHECK) "$(MSSQL_URL)" $(DBCHECK_TIMEOUT)

.PHONY: db-check
db-check: ## Fail unless the benchmark database is reachable
	@docker exec $(PG_CONTAINER) pg_isready -U bench -d bench >/dev/null 2>&1 \
		|| { echo "benchmark database not running; run 'make db-seed'"; exit 1; }
	@$(DBCHECK) "$(PG_URL)" $(DBCHECK_TIMEOUT)

# Its own check rather than a line in `db-check`, because it is a second server
# on a second port and the first one's answer says nothing about it. `nc` asks
# only whether anything is listening; the round trip after it asks in the one
# way that suits this container, with `sslmode=require` — a plaintext connection
# is what this server exists to refuse.
.PHONY: db-check-pgtls
db-check-pgtls: ## Fail unless the TLS-only PostgreSQL container is reachable
	@nc -z 127.0.0.1 $(PGTLS_PORT) >/dev/null 2>&1 \
		|| { echo "tls postgres not running; run 'make db-up-pgtls'"; exit 1; }
	@$(DBCHECK) "$(PGTLS_URL)" $(DBCHECK_TIMEOUT)

# Separate from db-check because the benchmarks want PostgreSQL and nothing
# else: making every `make bench` depend on a MongoDB container would be asking
# for a server that no benchmark touches.
.PHONY: db-check-mongo
db-check-mongo: ## Fail unless the MongoDB test container is reachable
	@docker exec $(MONGO_CONTAINER) mongosh --quiet --eval 'db.runCommand({ping:1})' \
		>/dev/null 2>&1 \
		|| { echo "mongodb not running; run 'make db-up-mongo'"; exit 1; }
	@$(DBCHECK) "$(MONGO_URL)" $(DBCHECK_TIMEOUT)

.PHONY: db-up-ssh
db-up-ssh: ## Start the SSH server the tunnel tests connect through
	@docker compose up -d ssh
	@echo "waiting for sshd..."
	@for i in $$(seq 1 60); do \
		docker exec $(SSH_CONTAINER) test -f /config/sshd/sshd_config 2>/dev/null && break; \
		sleep 1; \
	done
# The image ships `AllowTcpForwarding no`, and a forward is the whole reason
# this container exists — so without this it comes up healthy and refuses every
# tunnel with `administratively prohibited`, which reads like a bug in the
# client. Rewritten in place rather than mounted over, because the image
# generates this file on first start and would overwrite a bind mount; guarded
# by the grep so that starting an already-corrected container does not restart
# it for nothing.
#
# `PerSourcePenalties` goes with it, and for a sharper reason. OpenSSH 10 turns
# it on by default: a source address that fails to authenticate is blocked for a
# few seconds, and the block lengthens as failures accumulate. Half the tunnel
# tests exist to fail authentication, so the suite poisons its own address and
# the *next* test is dropped before it says anything — which arrives as
# `Disconnected`, and reads as the tunnel being broken rather than as the server
# refusing to talk to this machine. Measured: four refusals in a row, and a
# connection with a key the server knows is closed on sight.
#
# `MaxStartups` is the third, and it is there because this suite grew. The
# default is `10:30:100`: past ten connections that have not yet authenticated,
# sshd starts dropping new ones at random. `cargo test` runs the file's cases in
# parallel and several of them are *supposed* to fail to authenticate, so the
# suite reaches that threshold on its own — and what a drop arrives as is
# `Ssh(Disconnect)` on whichever unrelated case was unlucky. Measured: with
# eleven cases in flight it took a failing build to expose it, which is the
# worst way for a limit like this to be found.
#
# Guarded on the last line written rather than the first, so that a container
# corrected by an older version of this target is corrected again rather than
# left as it was — and the two settings are deleted before being written, so
# correcting one twice does not leave the file saying the same thing twice.
	@docker exec $(SSH_CONTAINER) grep -q '^MaxStartups' /config/sshd/sshd_config \
		|| { docker exec $(SSH_CONTAINER) sh -c \
				"sed -i '/^PerSourcePenalties /d; /^MaxStartups /d; \
					s/^AllowTcpForwarding no/AllowTcpForwarding yes/' /config/sshd/sshd_config \
					&& echo 'PerSourcePenalties no' >>/config/sshd/sshd_config \
					&& echo 'MaxStartups 100:30:200' >>/config/sshd/sshd_config" \
			&& docker restart $(SSH_CONTAINER) >/dev/null; }
# Waited for by reading the banner rather than with `nc -z`, which Docker's own
# forwarder answers whether or not sshd is behind it yet: the port is open the
# moment the container starts, so a `-z` loop fell through immediately and the
# check below then failed against a server that was two seconds from ready.
	@for i in $$(seq 1 60); do \
		nc -w 5 127.0.0.1 $(SSH_PORT) </dev/null 2>/dev/null | grep -q '^SSH-2\.0' && break; \
		sleep 1; \
	done
# The host keys are written down here rather than left to whoever runs the
# tests, for the same reason the TLS certificates are: the tunnel refuses to
# send a password to a server it has no record of, so a fixture with no
# known_hosts file is a fixture that cannot be used at all. Rewritten every
# time, because `docker rm` throws the host keys away with the container and a
# stale file would fail as a changed key — which is the one failure here that
# is supposed to mean something.
	@mkdir -p $(dir $(SSH_KNOWN_HOSTS))
# Generated once and kept, because `ssh-keygen` will not overwrite and because
# there is nothing here worth regenerating: these live under target/, which is
# already ignored, and they authorise a container bound to the loopback address.
# `dbclient_stranger` is deliberately never installed — a key the server has
# never heard of is the only way to check that a refusal reads as a refusal.
	@test -f $(SSH_KEY_DIR)/dbclient_test \
		|| ssh-keygen -q -t ed25519 -N "" -C dbclient-test -f $(SSH_KEY_DIR)/dbclient_test
	@test -f $(SSH_KEY_DIR)/dbclient_locked \
		|| ssh-keygen -q -t ed25519 -N hunter2 -C dbclient-locked -f $(SSH_KEY_DIR)/dbclient_locked
	@test -f $(SSH_KEY_DIR)/dbclient_stranger \
		|| ssh-keygen -q -t ed25519 -N "" -C dbclient-stranger -f $(SSH_KEY_DIR)/dbclient_stranger
# Installed with `docker exec` rather than through the image's PUBLIC_KEY, for
# the same reason the forwarding fix above is: the image builds this file on
# first start, so a value passed at create time is one a recreated container
# silently loses. Rewritten whole every time, which is what keeps a regenerated
# key from stacking up beside the one it replaced.
	@cat $(SSH_KEY_DIR)/dbclient_test.pub $(SSH_KEY_DIR)/dbclient_locked.pub \
		| docker exec -i $(SSH_CONTAINER) sh -c \
			'mkdir -p /config/.ssh && cat >/config/.ssh/authorized_keys \
				&& chown -R $(SSH_USER) /config/.ssh \
				&& chmod 700 /config/.ssh && chmod 600 /config/.ssh/authorized_keys'
	@ssh-keyscan -p $(SSH_PORT) -H 127.0.0.1 >$(SSH_KNOWN_HOSTS) 2>/dev/null
	@test -s $(SSH_KNOWN_HOSTS) \
		|| { echo "ssh-keyscan wrote nothing to $(SSH_KNOWN_HOSTS)"; exit 1; }
# The agents. Started only when the socket does not already answer — `ssh-add
# -l` exits 2 for "no agent there" and 1 for "an agent holding nothing", and
# only the first of those calls for a new daemon. Restarting on the second
# would leave one orphaned agent per run of this target, and orphan the empty
# one every single time.
	@SSH_AUTH_SOCK=$(SSH_AGENT_SOCK) ssh-add -l >/dev/null 2>&1; \
		test $$? -ne 2 \
			|| { rm -f $(SSH_AGENT_SOCK); ssh-agent -a $(SSH_AGENT_SOCK) >/dev/null; }
	@SSH_AUTH_SOCK=$(SSH_EMPTY_AGENT_SOCK) ssh-add -l >/dev/null 2>&1; \
		test $$? -ne 2 \
			|| { rm -f $(SSH_EMPTY_AGENT_SOCK); \
				ssh-agent -a $(SSH_EMPTY_AGENT_SOCK) >/dev/null; }
# Added every time rather than only when the agent was just started: a key added
# twice is a no-op, and a regenerated key otherwise sits in a directory the agent
# is still holding the previous version of.
	@SSH_AUTH_SOCK=$(SSH_AGENT_SOCK) ssh-add -q $(SSH_KEY_DIR)/dbclient_test
	@$(MAKE) --no-print-directory db-check-ssh

.PHONY: db-down-ssh
db-down-ssh: ## Stop and remove the SSH test container
	-docker rm -f $(SSH_CONTAINER)
# The agents go with it. They are processes on this machine rather than
# containers, so nothing else would ever stop them, and one left running holds a
# key the server it was for no longer exists to accept.
	-@pkill -f "ssh-agent -a $(SSH_AGENT_SOCK)" 2>/dev/null || true
	-@pkill -f "ssh-agent -a $(SSH_EMPTY_AGENT_SOCK)" 2>/dev/null || true
	-@rm -f $(SSH_AGENT_SOCK) $(SSH_EMPTY_AGENT_SOCK)

# Both halves, as everywhere else here: the config check answers whether this
# server will forward at all, and the banner read answers whether it can be
# reached from this machine through the port forward. `nc -z` alone would say
# yes to Docker's forwarder with nothing behind it.
.PHONY: db-check-ssh
db-check-ssh: ## Fail unless the SSH test container is up and will forward
	@docker exec $(SSH_CONTAINER) grep -q '^AllowTcpForwarding yes' /config/sshd/sshd_config \
		2>/dev/null \
		|| { echo "ssh server not running or not forwarding; run 'make db-up-ssh'"; exit 1; }
	@nc -w 5 127.0.0.1 $(SSH_PORT) </dev/null 2>/dev/null | grep -q '^SSH-2\.0' \
		|| { echo "ssh server did not answer on $(SSH_PORT); run 'make db-up-ssh'"; exit 1; }

# The one target that knows about all of them, which is only possible now that
# one file does. Worth having because the per-server `db-down-*` targets each
# name a container, so clearing the machine meant remembering which of fifteen
# had been started — and the ones left behind are exactly the ones nobody
# remembered.
#
# `--profile "*"` is not optional. Every service sits behind a profile so that a
# bare `docker compose up` cannot start all fifteen at once, and `down` obeys
# the same filter: without it this target selects nothing, removes nothing and
# exits 0 — a target that reports having cleared the machine and has not.
.PHONY: db-down-all
db-down-all: ## Stop and remove every test container
	docker compose --profile "*" down --remove-orphans

##@ Benchmarks

.PHONY: bench
bench: bench-core bench-app ## Every benchmark

.PHONY: bench-core
bench-core: db-check ## Core throughput: PostgreSQL to Arrow
	cargo run --release --example bench -p driver-postgres -- 8192
	@echo
	cargo run --release --example bench -p driver-postgres -- 8192 --retain

# The benchmarks stay on $(APP_BIN) deliberately. They measure the render path,
# where nothing in the bundle participates, and keeping them off `package` keeps
# a code-signing step out of the measurement loop.

.PHONY: bench-app
bench-app: release db-check ## Scroll frame times over 1M rows
	./$(APP_BIN) --bench --conn "$(PG_CONN)"

.PHONY: bench-verify
bench-verify: release db-check ## Prove result buffers cross the FFI without copying
	./$(APP_BIN) --bench --verify --conn "$(PG_CONN)"

# Screenshots are how rendering and layout defects get caught, so they capture
# the bundled app: Info.plist decides appearance and the menu's name, and a
# screenshot of the unbundled binary would not show either.
.PHONY: screenshot
screenshot: package db-check ## Capture the app window: make screenshot OUT=/tmp/grid.png TAB=content
	swift $(TOOLS)/capture-window.swift "$(or $(OUT),/tmp/grid.png)" \
		./$(APP_BUNDLE_BIN) --conn "$(PG_CONN)" --tab "$(or $(TAB),content)"

# The comparison sheet, over two schemas seeded outside the app. The seeding is
# here rather than in the capture flag because this is the one step that needs to
# know there is a container: the window is handed two schema names and asks the
# server about them like any other pair.
.PHONY: screenshot-diff
screenshot-diff: package db-check ## Capture the schema comparison: make screenshot-diff OUT=/tmp/diff.png
	docker exec -i $(PG_CONTAINER) psql -q -U bench -d bench < $(TOOLS)/seed-diff-schemas.sql
	swift $(TOOLS)/capture-window.swift "$(or $(OUT),/tmp/schema-diff.png)" \
		./$(APP_BUNDLE_BIN) --conn "$(PG_CONN)" --schema-diff diff_prod:diff_staging

# The diagram, over a schema seeded outside the app for the reason above. This is
# the one surface in the window that no check can look at — the rules behind the
# layout are all in `--verify-schema-diagram`, and whether the result is legible
# is a question only the shutter answers.
.PHONY: screenshot-diagram
screenshot-diagram: package db-check ## Capture the schema diagram: make screenshot-diagram OUT=/tmp/erd.png
	docker exec -i $(PG_CONTAINER) psql -q -U bench -d bench < $(TOOLS)/seed-diagram-schema.sql
	swift $(TOOLS)/capture-window.swift "$(or $(OUT),/tmp/schema-diagram.png)" \
		./$(APP_BUNDLE_BIN) --conn "$(PG_CONN)" --schema-diagram erd_demo

# The connection privileges sheet. Nothing is seeded: what it draws comes off
# the login itself, and `bench` is already the widest case here — a superuser
# holding all four role attributes and every privilege on the database, which is
# the long value the label column has to sit beside. Whether that wraps, clips
# or pushes the sheet out of shape is the one thing `--verify-login-info` cannot
# answer.
.PHONY: screenshot-login-info
screenshot-login-info: package db-check ## Capture the connection privileges: make screenshot-login-info OUT=/tmp/privileges.png
	swift $(TOOLS)/capture-window.swift "$(or $(OUT),/tmp/connection-privileges.png)" \
		./$(APP_BUNDLE_BIN) --conn "$(PG_CONN)" --login-info

##@ Baseline

.PHONY: baseline
baseline: baseline-jdbc ## Baseline measurements against the Java implementation

.PHONY: baseline-jdbc
baseline-jdbc: db-check ## JDBC data-layer throughput, for comparison
	$(BASELINE)/run-jdbc.sh

.PHONY: baseline-startup
baseline-startup: ## Startup time of a GUI binary: make baseline-startup EXE=/path/to/bin
	@test -n "$(EXE)" || { echo "usage: make baseline-startup EXE=/path/to/binary"; exit 1; }
	swift $(BASELINE)/launchtime.swift 120 "$(EXE)" $(ARGS)

##@ Housekeeping

.PHONY: clean
clean: ## Remove build artifacts
	cargo clean
	rm -rf $(APP_DIR)/.build dist

# etcd, through its JSON gateway. `/health` answers once the member is serving.
.PHONY: db-up-etcd
db-up-etcd: ## Start the etcd test container
	@docker compose up -d etcd
	@echo "waiting for etcd..."
	@for i in $$(seq 1 60); do \
		curl -fs http://127.0.0.1:$(ETCD_PORT)/health >/dev/null 2>&1 && break; \
		sleep 1; \
	done
	@curl -fs http://127.0.0.1:$(ETCD_PORT)/health >/dev/null; echo

.PHONY: db-down-etcd
db-down-etcd: ## Stop and remove the etcd test container
	-docker rm -f $(ETCD_CONTAINER)

.PHONY: db-check-etcd
db-check-etcd: ## Fail unless the etcd test container is reachable
	@curl -fs http://127.0.0.1:$(ETCD_PORT)/health >/dev/null 2>&1 \
		|| { echo "etcd not running; run 'make db-up-etcd'"; exit 1; }
	@$(DBCHECK) "etcd://127.0.0.1:$(ETCD_PORT)" $(DBCHECK_TIMEOUT)

.PHONY: test-etcd
test-etcd: db-check-etcd ## Integration tests behind etcd
	$(NEXTEST) --run-ignored=only -E 'package(=driver-etcd)'
	$(NEXTEST) --run-ignored=only -E 'binary_id(=dbconn::contract) and test(=etcd_satisfies_the_contract)'
