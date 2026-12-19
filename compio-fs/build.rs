use cfg_aliases::cfg_aliases;

fn main() {
    cfg_aliases! {
        noctime: { any(
            target_os = "freebsd",
            target_os = "openbsd",
            target_vendor = "apple"
        ) },
        solarish: { any(target_os = "illumos", target_os = "solaris") },
        gnulinux: { all(target_os = "linux", target_env = "gnu") },
        linux_all: { any(target_os = "linux", target_os = "android") },
        dirfd: { feature = "dir" },
        // The simulation backend of compio-driver, selected by `--cfg compio_sim`.
        sim: { all(compio_sim, target_os = "linux") },
    }
}
