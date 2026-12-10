# Rendezvous (pairing mailbox)

Machines pair with a short code (`agonso pair` on one, `agonso add <code>` on
the other). While they pair, they meet in a mailbox on this small Cloudflare
Worker. After pairing, machines talk to each other directly and the
rendezvous is not involved any more. The mailbox never sees the code and
can't read or forge the messages ([PROTOCOL.md](PROTOCOL.md)).

The public edition has no default rendezvous, so you run this one yourself.
It fits in Cloudflare's free plan (SQLite-backed Durable Objects).

## Deploy

```sh
cd rendezvous
npm install
npx wrangler login
# optional: set your own domain in wrangler.jsonc ("routes")
npm run deploy        # prints https://agonso-rendezvous.<account>.workers.dev
```

Then on every machine:

```sh
agonso config set rendezvous-url https://agonso-rendezvous.<account>.workers.dev
agonso doctor         # "Rendezvous … reachable"
```

## Develop

```sh
npm run dev           # http://127.0.0.1:8787
npm test              # mailbox integration test against the dev server
                      # (RENDEZVOUS_URL=https://… npm test for a deployed one)
```

For a test without Cloudflare, run `npx wrangler dev --ip 0.0.0.0 --port 8787` on one machine of your LAN
and use `agonso config set rendezvous-url http://<lan-ip>:8787`.
