import Foundation

/// Build edition of the app: the servers and pages this build points people to.
///
/// This is the **public** (LGPL) edition: there are no default servers. Pairing needs a
/// rendezvous you run yourself (`rendezvous/` in this repository); the daemon refuses servers
/// operated by Agonso. Relay plans do not exist in this edition (the daemon has no usage API,
/// so the app hides them).
enum Edition {
    static let name = "public"
    /// Manual download page (when Agonso cannot update itself).
    static let downloadPage = URL(string: "https://github.com/blazejzet/agonso-mac")!
    /// Not shown in this edition (no relay plans); kept so the shared views compile.
    static let plansURL = URL(string: "https://github.com/blazejzet/agonso-mac#relay")!
    /// No plans in this edition: nothing to fetch.
    static let plansAPI: URL? = nil
    /// Not shown in this edition (no relay plans); kept so the shared views compile.
    static let appStoreURL = URL(string: "https://github.com/blazejzet/agonso-mac")!
    /// Placeholder of the rendezvous field in Settings.
    static let rendezvousPlaceholder = "https://rendezvous.example.com"
    /// Footer of the pairing server setting.
    static let pairingFooter = "Pairing needs a rendezvous server you run yourself (see rendezvous/ in the repository)."
}
