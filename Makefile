.PHONY: debug release install uninstall test update clean help

PREFIX ?= $(HOME)/.local
CARGO_TARGET_DIR ?= target

debug:      ## Build the debug binary (default)
	cargo build --locked

release:    ## Build the optimised release binary
	cargo build --release --locked

install: release  ## Install pymapper into ~/.local/bin by default
	mkdir -p "$(PREFIX)/bin"
	install -m 755 "$(CARGO_TARGET_DIR)/release/pymapper" "$(PREFIX)/bin/pymapper"

uninstall:  ## Remove the installed pymapper binary
	rm -f "$(PREFIX)/bin/pymapper"

test:       ## Run the workspace tests
	cargo test --workspace --locked

update:     ## Update workspace dependencies in Cargo.lock
	cargo update

clean:      ## Remove build artefacts
	cargo clean

help:       ## Show this help
	@awk -F ':[^#]*##[ \t]*' 'BEGIN { \
		if (ENVIRON["NO_COLOR"] == "" && system("test -t 1") == 0) { \
			cyan = "\033[1;36m"; reset = "\033[0m" \
		} \
		print "Usage: make [target]\n" \
	} \
	NF > 1 && $$1 ~ /^[a-zA-Z0-9_-]+$$/ { \
		printf "  %s%-10s%s %s\n", cyan, $$1, reset, $$2 \
	}' $(MAKEFILE_LIST)
