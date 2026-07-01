#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PREFIX="${OGIT_PREFIX:-$HOME/.local}"
JOBS=""
DEPS_MODE="auto"
ASSUME_YES=0
RUN_TESTS=1
RUN_VERIFY=1
WITH_DOCS=0
WITH_GETTEXT=0
WITH_GUI=0
CHECK_ONLY=0
SYSTEM_INSTALL=0
DEPS_ALREADY_INSTALLED=0

usage() {
	cat <<'EOF'
Usage: ./setup.sh [options]

Build and install this Git fork plus the Rust `O-git` frontend.

Defaults:
  prefix:        $HOME/.local
  Git features: CLI-focused, NO_GETTEXT=YesPlease, NO_TCLTK=YesPlease
  tests:         targeted Git test + Rust tests
  verification:  install smoke test in a temporary repository

Options:
  --prefix DIR          Install under DIR.
  --user                Install under $HOME/.local.
  --system              Install under /usr/local, using sudo if needed.
  --install-deps        Install common build dependencies via apt/dnf/brew/etc.
  --no-install-deps     Do not install dependencies.
  -y, --yes             Non-interactive yes for dependency installation.
  -j, --jobs N          Parallel build jobs. Default: detected CPU count.
  --with-docs           Build and install man/html docs if doc deps are present.
  --with-gettext        Build with gettext/localization support.
  --with-gui            Build gitk/git-gui when Tcl/Tk is available.
  --skip-tests          Skip targeted Git and Rust tests.
  --skip-verify         Skip post-install smoke verification.
  --check               Only check detected tools and planned configuration.
  -h, --help            Show this help.

Environment:
  OGIT_PREFIX           Default prefix when --prefix is not supplied.
  MAKE                  Make command override.
  CC                    C compiler override honored by Git's Makefile.
  OGIT_TEST_GIT         Git path used by Rust integration tests.
  OGIT_GIT              Git path used by the installed O-git frontend.

After install, ensure PREFIX/bin is on PATH, for example:
  export PATH="$HOME/.local/bin:$PATH"
EOF
}

log() {
	printf '[setup] %s\n' "$*"
}

die() {
	printf '[setup] error: %s\n' "$*" >&2
	exit 1
}

have() {
	command -v "$1" >/dev/null 2>&1
}

detect_jobs() {
	if [ -n "$JOBS" ]; then
		printf '%s\n' "$JOBS"
	elif have nproc; then
		nproc
	elif have sysctl; then
		sysctl -n hw.ncpu 2>/dev/null || printf '2\n'
	else
		printf '2\n'
	fi
}

detect_make() {
	if [ -n "${MAKE:-}" ]; then
		printf '%s\n' "$MAKE"
	elif have gmake; then
		printf 'gmake\n'
	elif have make; then
		printf 'make\n'
	else
		printf 'make\n'
	fi
}

nearest_existing_parent() {
	local path="$1"
	while [ ! -e "$path" ]; do
		local parent
		parent="$(dirname "$path")"
		if [ "$parent" = "$path" ]; then
			break
		fi
		path="$parent"
	done
	printf '%s\n' "$path"
}

needs_sudo_for_path() {
	local parent
	parent="$(nearest_existing_parent "$1")"
	[ "$(id -u)" -ne 0 ] && [ ! -w "$parent" ]
}

sudo_cmd() {
	if [ "$(id -u)" -eq 0 ]; then
		"$@"
	elif have sudo; then
		sudo "$@"
	else
		die "sudo is required for this operation, or choose a writable --prefix"
	fi
}

install_cmd() {
	if needs_sudo_for_path "$1"; then
		sudo_cmd "${@:2}"
	else
		"${@:2}"
	fi
}

confirm_or_die() {
	local prompt="$1"
	if [ "$ASSUME_YES" -eq 1 ]; then
		return 0
	fi
	if [ ! -t 0 ]; then
		die "$prompt; rerun with --yes or --no-install-deps"
	fi
	printf '%s [y/N] ' "$prompt" >&2
	read -r answer
	case "$answer" in
		y|Y|yes|YES) ;;
		*) die "aborted" ;;
	esac
}

package_install() {
	local os
	os="$(uname -s)"
	DEPS_ALREADY_INSTALLED=1

	case "$os" in
		Darwin)
			if ! xcode-select -p >/dev/null 2>&1; then
				log "Xcode Command Line Tools are required."
				log "Starting installer. Re-run setup.sh after it completes."
				xcode-select --install || true
				exit 1
			fi
			if have brew; then
				confirm_or_die "Install/update common build dependencies with Homebrew?"
				brew install curl expat gettext openssl@3 pcre2 perl pkg-config rust
			else
				log "Homebrew not found. Continuing with system toolchain."
			fi
			;;
		Linux)
			if have apt-get; then
				confirm_or_die "Install common build dependencies with apt?"
				sudo_cmd apt-get update
				sudo_cmd apt-get install -y build-essential ca-certificates curl gettext libcurl4-openssl-dev libexpat1-dev libssl-dev libz-dev make perl pkg-config rustc cargo
			elif have dnf; then
				confirm_or_die "Install common build dependencies with dnf?"
				sudo_cmd dnf install -y cargo curl-devel expat-devel gcc gettext make openssl-devel perl pkgconf-pkg-config rust zlib-devel
			elif have yum; then
				confirm_or_die "Install common build dependencies with yum?"
				sudo_cmd yum install -y cargo curl-devel expat-devel gcc gettext make openssl-devel perl pkgconfig rust zlib-devel
			elif have pacman; then
				confirm_or_die "Install common build dependencies with pacman?"
				sudo_cmd pacman -S --needed --noconfirm base-devel cargo curl expat gettext openssl perl pkgconf rust zlib
			elif have zypper; then
				confirm_or_die "Install common build dependencies with zypper?"
				sudo_cmd zypper install -y cargo gcc gettext-tools libcurl-devel libexpat-devel make openssl-devel perl pkg-config rust zlib-devel
			elif have apk; then
				confirm_or_die "Install common build dependencies with apk?"
				sudo_cmd apk add build-base cargo curl-dev expat-dev gettext-dev openssl-dev perl pkgconf rust zlib-dev
			else
				log "No supported Linux package manager found. Continuing without dependency installation."
			fi
			;;
		FreeBSD)
			if have pkg; then
				confirm_or_die "Install common build dependencies with pkg?"
				sudo_cmd pkg install -y curl expat gettext-tools gmake p5-Error perl5 pkgconf rust
			else
				log "pkg not found. Continuing without dependency installation."
			fi
			;;
		MINGW*|MSYS*|CYGWIN*)
			if have pacman; then
				confirm_or_die "Install common MSYS2 build dependencies with pacman?"
				local mingw_prefix="${MINGW_PACKAGE_PREFIX:-mingw-w64-x86_64}"
				pacman -S --needed --noconfirm base-devel git make perl "${mingw_prefix}-curl" "${mingw_prefix}-expat" "${mingw_prefix}-gcc" "${mingw_prefix}-gettext" "${mingw_prefix}-openssl" "${mingw_prefix}-pcre2" "${mingw_prefix}-rust" "${mingw_prefix}-zlib"
			else
				log "pacman not found. Continuing without dependency installation."
			fi
			;;
		*)
			log "Unsupported OS for automatic dependency installation: $os"
			;;
	esac
}

check_tools() {
	local make_cmd="$1"
	local missing=""

	have "$make_cmd" || missing="$missing $make_cmd"
	have cc || have gcc || have clang || missing="$missing cc"
	have perl || missing="$missing perl"
	have cargo || missing="$missing cargo"
	have rustc || missing="$missing rustc"

	if [ -n "$missing" ]; then
		if [ "$DEPS_MODE" = "no" ]; then
			die "missing required tools:$missing"
		fi
		if [ "$DEPS_ALREADY_INSTALLED" -eq 0 ] &&
			{ [ "$DEPS_MODE" = "yes" ] || [ "$DEPS_MODE" = "auto" ]; }; then
			package_install
		fi
	fi

	have "$make_cmd" || die "make command not found after dependency step: $make_cmd"
	have cc || have gcc || have clang || die "C compiler not found after dependency step"
	have perl || die "perl not found after dependency step"
	have cargo || die "cargo not found after dependency step"
	have rustc || die "rustc not found after dependency step"
}

make_vars() {
	printf 'prefix=%s\n' "$PREFIX"
	if [ "$WITH_GETTEXT" -eq 0 ]; then
		printf '%s\n' 'NO_GETTEXT=YesPlease'
	fi
	if [ "$WITH_GUI" -eq 0 ]; then
		printf '%s\n' 'NO_TCLTK=YesPlease'
	fi
}

run_make() {
	local make_cmd="$1"
	shift
	local vars=()
	while IFS= read -r line; do
		vars+=("$line")
	done < <(make_vars)
	"$make_cmd" -C "$ROOT_DIR" "${vars[@]}" "$@"
}

install_make() {
	local make_cmd="$1"
	shift
	local vars=()
	while IFS= read -r line; do
		vars+=("$line")
	done < <(make_vars)
	if needs_sudo_for_path "$PREFIX"; then
		sudo_cmd "$make_cmd" -C "$ROOT_DIR" "${vars[@]}" "$@"
	else
		"$make_cmd" -C "$ROOT_DIR" "${vars[@]}" "$@"
	fi
}

sh_quote() {
	printf "'"
	printf '%s' "$1" | sed "s/'/'\\\\''/g"
	printf "'"
}

install_frontend() {
	local bindir="$PREFIX/bin"
	local libdir="$PREFIX/libexec/O-git"
	local real_bin="$libdir/O-git"
	local wrapper="$bindir/O-git"
	local built_bin="$ROOT_DIR/o-git/target/release/O-git"
	local tmp_wrapper
	local git_lit real_lit

	log "Building Rust frontend"
	cargo build --manifest-path "$ROOT_DIR/o-git/Cargo.toml" --release

	tmp_wrapper="$(mktemp "${TMPDIR:-/tmp}/o-git-wrapper.XXXXXX")"
	git_lit="$(sh_quote "$PREFIX/bin/git")"
	real_lit="$(sh_quote "$real_bin")"
	cat >"$tmp_wrapper" <<EOF
#!/usr/bin/env sh
if [ -z "\${OGIT_GIT:-}" ]; then
	OGIT_GIT=$git_lit
fi
export OGIT_GIT
exec $real_lit "\$@"
EOF

	install_cmd "$libdir" install -d "$libdir"
	install_cmd "$bindir" install -d "$bindir"
	install_cmd "$real_bin" install -m 755 "$built_bin" "$real_bin"
	install_cmd "$wrapper" install -m 755 "$tmp_wrapper" "$wrapper"
	rm -f "$tmp_wrapper"
}

run_tests() {
	local make_cmd="$1"
	log "Running targeted Git integration test"
	run_make "$make_cmd" "T=t1025-o-git.sh" test
	log "Running Rust unit and deep integration tests"
	OGIT_TEST_GIT="$ROOT_DIR/bin-wrappers/git" cargo test --manifest-path "$ROOT_DIR/o-git/Cargo.toml"
}

verify_install() {
	local git_bin="$PREFIX/bin/git"
	local o_git_bin="$PREFIX/bin/O-git"
	local tmp repo graph ref type

	log "Verifying installed commands"
	[ -x "$git_bin" ] || die "installed git not executable: $git_bin"
	[ -x "$o_git_bin" ] || die "installed O-git not executable: $o_git_bin"

	tmp="$(mktemp -d "${TMPDIR:-/tmp}/o-git-setup.XXXXXX")"
	repo="$tmp/repo"
	mkdir -p "$repo/configs" "$repo/results"
	printf 'lr=0.001\n' >"$repo/configs/config.txt"
	printf '{"loss":0.42}\n' >"$repo/results/metrics.json"

	"$git_bin" -C "$repo" init -q
	"$git_bin" -C "$repo" config user.email setup@example.local
	"$git_bin" -C "$repo" config user.name Setup
	"$git_bin" -C "$repo" add configs results
	"$git_bin" -C "$repo" commit -qm setup-smoke

	graph="$("$o_git_bin" snapshot --root "$repo" --intent setup-smoke --input configs/config.txt --output results/metrics.json)"
	ref="$("$git_bin" -C "$repo" rev-parse refs/graphs/main)"
	type="$("$git_bin" -C "$repo" cat-file -t "$graph")"

	[ "$graph" = "$ref" ] || die "refs/graphs/main does not point to frontend snapshot"
	[ "$type" = "blob" ] || die "graph object is not a blob: $type"
	[ ! -e "$repo/.o-git" ] || die "frontend created local .o-git store"
	[ ! -e "$repo/O-git.lock" ] || die "frontend created local O-git.lock"
	"$o_git_bin" fsck --root "$repo" "$graph" >/dev/null

	rm -rf "$tmp"
	log "Install smoke test passed"
}

print_summary() {
	cat <<EOF

Installed:
  Git fork:        $PREFIX/bin/git
  Rust frontend:  $PREFIX/bin/O-git
  Graph ref:       refs/graphs/main

Try:
  $PREFIX/bin/O-git snapshot
  $PREFIX/bin/O-git run -- python train.py
  $PREFIX/bin/git O-git snapshot --intent "manual graph" HEAD

Add to PATH if needed:
  export PATH="$PREFIX/bin:\$PATH"
EOF
}

while [ "$#" -gt 0 ]; do
	case "$1" in
		--prefix)
			[ "$#" -ge 2 ] || die "--prefix requires a directory"
			PREFIX="$2"
			shift 2
			;;
		--prefix=*)
			PREFIX="${1#--prefix=}"
			shift
			;;
		--user)
			PREFIX="$HOME/.local"
			SYSTEM_INSTALL=0
			shift
			;;
		--system)
			PREFIX="/usr/local"
			SYSTEM_INSTALL=1
			shift
			;;
		--install-deps)
			DEPS_MODE="yes"
			shift
			;;
		--no-install-deps)
			DEPS_MODE="no"
			shift
			;;
		-y|--yes)
			ASSUME_YES=1
			shift
			;;
		-j|--jobs)
			[ "$#" -ge 2 ] || die "$1 requires a value"
			JOBS="$2"
			shift 2
			;;
		--jobs=*)
			JOBS="${1#--jobs=}"
			shift
			;;
		--with-docs)
			WITH_DOCS=1
			shift
			;;
		--with-gettext)
			WITH_GETTEXT=1
			shift
			;;
		--with-gui)
			WITH_GUI=1
			shift
			;;
		--skip-tests)
			RUN_TESTS=0
			shift
			;;
		--skip-verify)
			RUN_VERIFY=0
			shift
			;;
		--check)
			CHECK_ONLY=1
			shift
			;;
		-h|--help)
			usage
			exit 0
			;;
		*)
			die "unknown option: $1"
			;;
	esac
done

case "$PREFIX" in
	/*) ;;
	*) PREFIX="$(pwd)/$PREFIX" ;;
esac
PREFIX="${PREFIX%/}"
MAKE_CMD="$(detect_make)"
JOBS="$(detect_jobs)"

log "Source: $ROOT_DIR"
log "Prefix: $PREFIX"
log "Make: $MAKE_CMD"
log "Jobs: $JOBS"
log "Dependency mode: $DEPS_MODE"
if [ "$SYSTEM_INSTALL" -eq 1 ]; then
	log "System install requested"
fi
if [ "$WITH_GETTEXT" -eq 0 ]; then
	log "Git gettext disabled for portable CLI install"
fi
if [ "$WITH_GUI" -eq 0 ]; then
	log "Git GUI/TclTk disabled for portable CLI install"
fi

if [ "$DEPS_MODE" = "yes" ]; then
	package_install
fi

check_tools "$MAKE_CMD"

if [ "$CHECK_ONLY" -eq 1 ]; then
	log "Check-only mode completed"
	exit 0
fi

log "Building Git fork"
run_make "$MAKE_CMD" "-j$JOBS" all

if [ "$RUN_TESTS" -eq 1 ]; then
	run_tests "$MAKE_CMD"
fi

log "Installing Git fork"
install_make "$MAKE_CMD" install

if [ "$WITH_DOCS" -eq 1 ]; then
	log "Building and installing Git docs"
	run_make "$MAKE_CMD" doc
	install_make "$MAKE_CMD" install-doc install-html
fi

install_frontend

if [ "$RUN_VERIFY" -eq 1 ]; then
	verify_install
fi

print_summary
