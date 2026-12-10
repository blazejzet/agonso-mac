import Darwin
import Foundation

/// Starts `agonso daemon` as its own responsible process, the same way the `agonso` CLI does.
///
/// macOS attributes privacy decisions such as Local Network access to the process responsible
/// for a program: normally whoever started it. Started by this app, the daemon would be judged as
/// Agonso.app; started from Terminal or by a previous daemon after an update, as something else,
/// and only some of those would be allowed. Disclaiming responsibility makes macOS judge the
/// daemon as itself (the signed `agonso` binary with its embedded usage description) every time.
enum DaemonSpawner {
    private typealias Disclaim = @convention(c) (UnsafeMutablePointer<posix_spawnattr_t?>, Int32) -> Int32

    struct SpawnError: LocalizedError {
        let code: Int32
        var errorDescription: String? { String(cString: strerror(code)) }
    }

    /// Spawn `binary arguments…` with stdout/stderr appended to `log`; returns its pid.
    static func spawn(binary: URL, arguments: [String], environment: [String: String], log: URL) throws -> pid_t {
        var attr: posix_spawnattr_t?
        var actions: posix_spawn_file_actions_t?
        posix_spawnattr_init(&attr)
        posix_spawn_file_actions_init(&actions)
        defer {
            posix_spawnattr_destroy(&attr)
            posix_spawn_file_actions_destroy(&actions)
        }
        // Own process group; no descriptors of the app besides 0, 1, 2.
        posix_spawnattr_setflags(&attr, Int16(POSIX_SPAWN_SETPGROUP | POSIX_SPAWN_CLOEXEC_DEFAULT))
        posix_spawnattr_setpgroup(&attr, 0)
        // Long-standing libSystem call, looked up at run time: if it is missing the daemon still
        // starts, only attributed to the app.
        if let symbol = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "responsibility_spawnattrs_setdisclaim") {
            _ = unsafeBitCast(symbol, to: Disclaim.self)(&attr, 1)
        }
        posix_spawn_file_actions_addopen(&actions, 0, "/dev/null", O_RDONLY, 0)
        posix_spawn_file_actions_addopen(&actions, 1, log.path, O_WRONLY | O_APPEND | O_CREAT, 0o644)
        posix_spawn_file_actions_adddup2(&actions, 1, 2)

        let argv = ([binary.path] + arguments).map { strdup($0) } + [nil]
        let envp = environment.map { strdup("\($0.key)=\($0.value)") } + [nil]
        defer {
            argv.forEach { free($0) }
            envp.forEach { free($0) }
        }
        var pid: pid_t = 0
        let rc = posix_spawn(&pid, binary.path, &actions, &attr, argv, envp)
        guard rc == 0 else { throw SpawnError(code: rc) }
        return pid
    }
}
