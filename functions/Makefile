# Optional PostgreSQL server bindings. Client-only projects never run this file.
TERLAN_ROOT ?= ../../terlan
ROOT := $(abspath $(TERLAN_ROOT))
ABI := $(ROOT)/compiler/embedding
COMPILER := $(ROOT)/bin/terlc
OUT := _build
SQL_VERIFIER ?= ../verifier/target/debug/terlan-postgres-verify
TEMPLATE_ROOT ?= $(ROOT)

.PHONY: all embedding check check-template
all: $(OUT)/pg-bind

embedding:
	$(MAKE) -C "$(ROOT)" embedding TERLC="$(COMPILER)"

$(OUT):
	mkdir -p "$@"

$(OUT)/pg-bind: generator/generate.cpp $(ABI)/include/terlan.h Makefile | embedding $(OUT)
	$(CXX) $(CXXFLAGS) -std=c++17 -Wall -Wextra -Werror -I"$(ABI)/include" "$<" \
	    -L"$(ABI)/_build" -lterlan -Wl,-rpath,"$(ABI)/_build" -o "$@.new"
	mv "$@.new" "$@"

../verifier/target/debug/terlan-postgres-verify: ../verifier/Cargo.toml ../verifier/Cargo.lock $(shell find ../verifier/src -name '*.rs')
	cargo build --locked --manifest-path ../verifier/Cargo.toml --target-dir ../verifier/target --bin terlan-postgres-verify

check-template: $(SQL_VERIFIER)
check check-template: all
	TERLAN_ROOT="$(ROOT)" TEMPLATE_ROOT="$(if $(filter check-template,$@),$(abspath $(TEMPLATE_ROOT)))" \
	    SQL_VERIFIER="$(abspath $(SQL_VERIFIER))" CC="$(CC)" \
	    tests/with-test-db bash tests/check.sh

# Use the same self-hosted compiler for exports and the listener.
.PHONY: check-events
check-events: all
	$(MAKE) -C ../notifications
	TERLAN_ROOT="$(ROOT)" CC="$(CC)" \
	    tests/with-test-db bash -ec 'bash tests/triggers.sh && cd .. && bash notifications/tests/check.sh'
