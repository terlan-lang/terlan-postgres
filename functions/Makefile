# Optional PostgreSQL server bindings. Client-only projects never run this file.
TERLAN_ROOT ?= ../../terlan
ROOT := $(abspath $(TERLAN_ROOT))
ABI := $(ROOT)/compiler/embedding
COMPILER := $(ROOT)/bin/terlc
OUT := _build

.PHONY: all embedding check
all: $(OUT)/pg-bind

embedding:
	$(MAKE) -C "$(ROOT)" embedding TERLC="$(COMPILER)"

$(OUT):
	mkdir -p "$@"

$(OUT)/pg-bind: generator/generate.cpp $(ABI)/include/terlan.h Makefile | embedding $(OUT)
	$(CXX) $(CXXFLAGS) -std=c++17 -Wall -Wextra -Werror -I"$(ABI)/include" "$<" \
	    -L"$(ABI)/_build" -lterlan -Wl,-rpath,"$(ABI)/_build" -o "$@.new"
	mv "$@.new" "$@"

check: all
	TERLAN_ROOT="$(ROOT)" CC="$(CC)" \
	    tests/with-test-db bash tests/check.sh

# Use the same self-hosted compiler for exports and the listener.
.PHONY: check-events
check-events: all
	$(MAKE) -C ../notifications
	TERLAN_ROOT="$(ROOT)" CC="$(CC)" \
	    tests/with-test-db bash -ec 'bash tests/triggers.sh && cd .. && bash notifications/tests/check.sh'
