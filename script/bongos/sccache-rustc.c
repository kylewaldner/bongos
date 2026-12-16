/* RUSTC_WRAPPER for the CI jobs that use sccache (script/bongos/sccache-setup builds this).
 *
 * Cargo sets CARGO_PRIMARY_PACKAGE for the packages a command names (each of them with --workspace, only the listed
 * ones with -p), and sccache hashes every CARGO_* variable except a short list. A crate built as a dependency of a
 * `-p` build therefore gets another cache key than the same crate in a `--workspace` build, and a snapshot warmed by
 * one command misses for the other. This drops that one variable and runs sccache with everything else unchanged.
 *
 * It is a program, not a shell script: a shell drops variables whose names are not valid identifiers, such as
 * CARGO_BIN_EXE_bongos-fake-kotlin-server, which the test crates read at compile time.
 */
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

int main(int argc, char **argv) {
  (void)argc;
  unsetenv("CARGO_PRIMARY_PACKAGE");
  argv[0] = "sccache";
  execvp("sccache", argv);
  perror("sccache-rustc: cannot run sccache");
  return 127;
}
