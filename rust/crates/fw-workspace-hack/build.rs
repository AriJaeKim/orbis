// Hakari uses distinct aliases for the two major syn versions. Keep the
// build-graph feature unification explicit, including the Windows toolchain.
use syn_7b89eefb6aaa9bf3 as _;
#[cfg(all(target_arch = "x86_64", target_os = "windows", target_env = "msvc"))]
use syn_f595c2ba2a3f28df as _;

fn main() {}
