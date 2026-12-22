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
    /// Name of the relay used when none is set; `nil`: there is none (direct connections only).
    static let defaultRelayName: String? = nil
    /// The public n0 relays can't be chosen in this edition.
    static let publicN0Relays = false
    /// How to run your own relay.
    static let relayGuideURL = URL(string: "https://github.com/blazejzet/agonso-mac/blob/main/packaging/relay/README.md")!
    /// Footer of the relay setting.
    static let relayFooter = "Macs connect directly when they can. Without a relay of your own, Macs that "
        + "can't reach each other directly stay apart."
}
