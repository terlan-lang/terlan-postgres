# The listener only needs the PostgreSQL client development package.
OUT := _build
PQ_CFLAGS ?= $(shell pkg-config --cflags libpq)
PQ_LIBS ?= $(shell pkg-config --libs libpq)
.PHONY: all
all: $(OUT)/terlan-pg-listen

$(OUT)/terlan-pg-listen: listen.c Makefile
	mkdir -p $(OUT)
	$(CC) $(CFLAGS) -std=c11 -Wall -Wextra -Werror $(PQ_CFLAGS) $< $(PQ_LIBS) -o $@.new
	mv $@.new $@
