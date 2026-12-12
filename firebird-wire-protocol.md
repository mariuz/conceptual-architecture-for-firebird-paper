# The Firebird 6 Wire Protocol and SRP Authentication

This companion to [Conceptual Architecture for Firebird](README.md) documents the **REMOTE** subsystem from the outside: the bytes that travel between a client and a Firebird 6 server. It complements the architectural view (Figure 1's remote-connection system, and Figure 6's provider split) with the concrete packet exchange, then goes deep on **SRP** — the Secure Remote Password authentication Firebird has used since version 3 — including exactly where Firebird's implementation diverges from the SRP papers and RFCs, and what its `Srp256` variant improves.

Every protocol fact here is drawn from the Firebird source vendored in this repository at [`extern/firebird`](extern/firebird) (chiefly [`src/remote/protocol.h`](https://github.com/FirebirdSQL/firebird/blob/master/src/remote/protocol.h) and [`src/auth/SecureRemotePassword/`](https://github.com/FirebirdSQL/firebird/tree/master/src/auth/SecureRemotePassword)), and every code sample in [`samples/`](samples/) was run against a live Firebird 6.0 server.

**Table of Contents**

* [Where this fits in the architecture](#where-this-fits-in-the-architecture)
* [Packet model: opcodes and XDR](#packet-model-opcodes-and-xdr)
* [Protocol versions](#protocol-versions)
* [The connection lifecycle](#the-connection-lifecycle)
* [SRP authentication in depth](#srp-authentication-in-depth)
* [How Firebird's SRP differs from the papers](#how-firebirds-srp-differs-from-the-papers)
* [What Srp256 improves](#what-srp256-improves)
* [Wire encryption: from the session key to the cipher](#wire-encryption-from-the-session-key-to-the-cipher)
* [The fetch batch, and the bugs that only exist past it](#the-fetch-batch-and-the-bugs-that-only-exist-past-it)
* [A cursor is consumed by its fetch](#a-cursor-is-consumed-by-its-fetch)
* [Every object on a connection shares one id space](#every-object-on-a-connection-shares-one-id-space)
* [An attach that cannot open the file says so at attach time](#an-attach-that-cannot-open-the-file-says-so-at-attach-time)
* [A reply with a hole in it is not an answer](#a-reply-with-a-hole-in-it-is-not-an-answer)
* [A request is a co-routine](#a-request-is-a-co-routine)
* [Protocol comparison: PostgreSQL and MySQL](#protocol-comparison-postgresql-and-mysql)
* [Worked examples](#worked-examples)
* [Client implementations (Node.js / TypeScript and others)](#client-implementations-nodejs--typescript-and-others)
* [Further research: papers, RFCs and videos](#further-research-papers-rfcs-and-videos)

## Where this fits in the architecture

In the paper's terms, everything below happens inside the **remote connection system (REMOTE)** and, on the server, up to the point where the **Y-valve** hands the attach call to the **Engine** provider. The client library (`fbclient`) contains the client half; a Firebird server process (or, for embedded, nothing at all — the Engine provider is loaded in-process and no wire protocol is used) contains the server half. The protocol is deliberately defined in terms of self-contained *blocks* rather than a stream of messages, "to separate the protocol from the transport layer" (comment in `protocol.h`), which is why the same opcodes run unchanged over TCP/IP, over the Windows-only XNET shared-memory transport, and over the WireCrypt-encrypted channel.

## Packet model: opcodes and XDR

A packet begins with a 4-byte **operation code** and is followed by operation-specific fields encoded in **XDR** (RFC 4506): 32-bit integers in big-endian, and variable-length "opaque" data as a 4-byte length, the bytes, then zero-padding up to a 4-byte boundary. `samples/nodejs/srp-handshake.js` implements exactly this encoding in its `Writer`/`Reader` classes.

The opcodes are the `enum` `P_OP` in [`protocol.h`](https://github.com/FirebirdSQL/firebird/blob/master/src/remote/protocol.h). The commented-out ranges (5, 7–8, 10–18, 45–47) are a fossil record of the architecture's history: the old page-server and lock-manager-over-the-wire operations that Vulcan and later the unified-server work removed. The opcodes still in use for a normal session are a small subset:

| Opcode | # | Meaning |
|---|---|---|
| `op_connect` | 1 | Client's opening packet: protocol versions offered + first auth data |
| `op_accept` | 3 | Server selects a protocol (pre-auth-plugin servers) |
| `op_reject` | 4 | No protocol/plugin in common |
| `op_response` | 9 | Generic response: object handle + status vector |
| `op_attach` / `op_create` | 19 / 20 | Attach to / create a database |
| `op_detach` / `op_drop_database` | 21 / 81 | Close / delete a database |
| `op_transaction` … `op_commit` … `op_rollback` | 29, 30, 31 | Transaction control |
| `op_allocate_statement` … `op_prepare_statement` … `op_execute` … `op_fetch` … `op_free_statement` | 62, 68, 63, 65, 67 | The DSQL statement lifecycle |
| `op_cont_auth` | 92 | Continue a multi-step authentication (SRP phase 2+) |
| `op_crypt` / `op_crypt_key_callback` | 96 / 97 | Start wire encryption / key callback for db encryption |
| `op_cond_accept` | 98 | Accept protocol **and** ask the client to continue auth before attach |
| `op_accept_data` | 94 | Accept protocol and return some auth data |
| `op_batch_create` … `op_batch_exec` … `op_batch_sync` | 99–111 | Batch API (protocol 17+) |
| `op_fetch_scroll` | 112 | Scrollable cursor fetch (protocol 18+) |
| `op_inline_blob` | 114 | Inline small blobs with the result row (protocol 19+) |

## Protocol versions

Since protocol 11, Firebird sets the high bit (`FB_PROTOCOL_FLAG = 0x8000`) in the version number to distinguish itself from the last Borland InterBase protocol. An `op_connect` packet offers a *list* of `(version, architecture, min-type, max-type, weight)` tuples; the server picks the highest it also supports and returns it. Because servers ignore versions they do not recognize, a client can safely offer the whole list — as `samples/nodejs/srp-handshake.js` does, offering 13 through 20.

The versions and the feature each one added (from the comments in `protocol.h`):

| Version | On the wire | Added |
|---|---|---|
| 10 | `10` | Warnings; no status-code encoding |
| 11 | `0x800B` | Separation from InterBase; user-auth operations (`op_authenticate_user`, `op_trusted_auth`) |
| 12 | `0x800C` | Asynchronous `op_cancel` |
| 13 | `0x800D` | **Authentication plugins** (`op_cont_auth`) and packed, null-aware SQL messages — the basis of SRP; **Firebird 3** |
| 14 | `0x800E` | Fix to the database crypt-key callback |
| 15 | `0x800F` | Crypt-key callback at connect phase |
| 16 | `0x8010` | Statement timeouts; **Firebird 4** |
| 17 | `0x8011` | `op_batch_*`, `op_info_batch` |
| 18 | `0x8012` | `op_fetch_scroll` (scrollable cursors over the wire); **Firebird 5** |
| 19 | `0x8013` | `op_inline_blob` |
| 20 | `0x8014` | Flags passed to `IStatement::prepare`; **Firebird 6** (verified: our FB6 server negotiates 20) |

The `architecture` field is almost always `arch_generic` (1); the historical per-CPU architecture negotiation for XDR shortcuts is effectively unused. The `min-type`/`max-type` fields negotiate the *packet type* (`ptype_batch_send`, `ptype_lazy_send`, …), and the high bit of the max-type carries the optional zlib **wire-compression** flag (`pflag_compress`), documented in [`doc/README.wire.compression.html`](https://github.com/FirebirdSQL/firebird/blob/master/doc/README.wire.compression.html).

## The connection lifecycle

A modern (protocol 13+) authenticated, encrypted session looks like this. Authentication runs in **cleartext** — that is the entire point of SRP, and is safe because an eavesdropper learns nothing usable — and wire encryption begins only afterwards, keyed by the secret the two sides just derived.

```mermaid
sequenceDiagram
    participant C as Client (fbclient / node-firebird)
    participant S as Server (Y-valve → Srp plugin → Engine)

    Note over C,S: 1. Negotiation + first auth step (one packet)
    C->>S: op_connect [proto 13..20 — CNCT_login, CNCT_plugin_list=Srp256,Srp, CNCT_specific_data = A]
    alt no protocol/plugin in common
        S-->>C: op_reject
    else
        S-->>C: op_cond_accept [chosen proto — plugin=Srp256 — salt + B]
    end

    Note over C,S: 2. Client proves knowledge of the password
    C->>S: op_cont_auth [proof M]
    S-->>C: op_response [OK]  (or an auth error in the status vector)

    Note over C,S: 3. Turn on wire encryption (keyed by session key K)
    C->>S: op_crypt [plugin=Arc4/ChaCha — key="Symmetric"]  (last cleartext packet)
    S-->>C: op_response [OK]  (already encrypted)

    Note over C,S: 4. Now attach — no password in the DPB
    C->>S: op_attach [db path — DPB: user name, charset, ...]
    S-->>C: op_response [attachment handle]

    Note over C,S: 5. Statements: allocate → prepare → execute → fetch → free
    C->>S: op_detach
    S-->>C: op_response
```

The `op_connect` packet carries a **user identification block**: a sequence of tag/length/value triples (`CNCT_login`, `CNCT_plugin_name`, `CNCT_plugin_list`, `CNCT_specific_data`, `CNCT_client_crypt`, …) defined near the bottom of `protocol.h`. `CNCT_specific_data` is chunked into ≤254-byte pieces each prefixed with a sequence byte, because the client's SRP public key is 1024 bits of hex text. `CNCT_client_crypt` announces the client's wire-encryption stance (`DISABLED`/`ENABLED`/`REQUIRED`); a server whose `WireCrypt = Enabled` (the default) rejects a `DISABLED` client with `isc_wirecrypt_incompatible` — a real error the samples had to account for.

`op_cond_accept` (opcode 98) is the key Firebird-3-era addition: it lets the server accept the protocol **and** demand that authentication complete *before* the `op_attach`, folding what used to be separate steps into the handshake.

## SRP authentication in depth

SRP is an **augmented password-authenticated key exchange (PAKE)**: the client proves it knows the password and both sides derive a shared session key, without the password (or anything from which it can be recovered offline by a passive eavesdropper) ever crossing the wire, and without the server storing the password itself. Firebird implements **SRP-6a** (Tom Wu; see [RFC 2945](https://www.rfc-editor.org/rfc/rfc2945) and, for the TLS parameter groups, [RFC 5054](https://www.rfc-editor.org/rfc/rfc5054)).

**Setup (at user creation).** The `Srp` user manager picks a random 32-byte **salt** `s` and stores, in the security database, the salt and a **verifier**

```
x = SHA1(s | SHA1(USERNAME ':' password))
v = g^x mod N
```

It never stores the password. `N` is a fixed 1024-bit safe prime and `g = 2` (both hard-coded in [`srp.cpp`](https://github.com/FirebirdSQL/firebird/blob/master/src/auth/SecureRemotePassword/srp.cpp); this is Tom Wu's original demonstration group, not one of the RFC 5054 appendix groups). Note the username is folded into `x`, so renaming a user invalidates the verifier — matching RFC 2945.

**The exchange** (numbered as in the "Order of battle" comment in [`srp.h`](https://github.com/FirebirdSQL/firebird/blob/master/src/auth/SecureRemotePassword/srp.h)):

1. Client picks a random private `a` and sends `A = g^a mod N` (in `op_connect`).
2. Server looks up `s` and `v`, picks a random private `b`, and sends `s` and `B = (k·v + g^b) mod N`, where `k = SHA1(N | PAD(g))` (in `op_cond_accept`).
3. Both compute the scramble `u = SHA1(A | B)` and the shared secret:
   * client: `S = (B − k·g^x) ^ (a + u·x) mod N`
   * server: `S = (A · v^u) ^ b mod N`
   These are algebraically equal. The **session key** is `K = SHA1(S)`.
4. Client sends the **proof** `M = H(H(N) ⊕ H(g), H(USERNAME), s, A, B, K)` (in `op_cont_auth`); the server recomputes it and compares. `H` is SHA-256 for `Srp256`, SHA-1 for legacy `Srp`.

The payoff is visible in the sample output: the password is never transmitted, and `K` — derived independently on both sides — becomes the wire-encryption key without itself ever being sent.

## How Firebird's SRP differs from the papers

Reading [`srp.cpp`](https://github.com/FirebirdSQL/firebird/blob/master/src/auth/SecureRemotePassword/srp.cpp) against RFC 2945/5054 turns up several deviations. They are self-consistent (client and server agree, so authentication works), but they matter to anyone writing an independent client — the pure-JS `node-firebird` driver carries code comments about bugs caused by exactly these points, reproduced in [`samples/nodejs/srp-handshake.js`](samples/nodejs/srp-handshake.js):

1. **`u` (and `S`) hash the *minimal* magnitude bytes, not the padded form.** RFC 5054 specifies `u = SHA1(PAD(A) | PAD(B))` with both operands zero-padded to `|N|` = 128 bytes. Firebird's `computeScramble()` calls `processStrippedInt`, which hashes the big-integer's minimal big-endian encoding and *strips* a leading zero byte. An independent client that pads here (or that carries a spurious leading zero) computes a different `u` whenever `A` or `B` has a high zero byte — roughly a 1-in-256 chance per connection, i.e. sporadic, maddening auth failures. (Only `k = SHA1(N | PAD(g))` uses padding, and only for `g`.)

2. **The session key `K` is a fixed-length digest that may start with `0x00`.** `K = SHA1(S)` is 20 raw bytes. Firebird hashes those 20 bytes directly into the proof (`digest.process(sessionKey)`) and uses them directly as the cipher key. A client that routes `K` through a big-integer type drops any leading zero byte (~1 connection in 256) and then both the proof and the derived cipher key diverge. The live run in [Worked examples](#worked-examples) actually produced a `K` beginning `00…`, exercising this path.

3. **The proof's `n1` uses modular *exponentiation*, not XOR.** RFC 2945 defines the first proof term as `H(N) XOR H(g)`. Firebird's `clientProof()` computes `n1 = H(N)^H(g) mod N` with `BigInteger::modPow` — the `^` in the source comment `H(H(prime) ^ H(g), ...)` was read as "power", not "xor". Harmless once both ends agree, but it means Firebird's proof is not the RFC's proof.

4. **The proof mixes hash functions.** In `Srp256`, the *outer* proof digest is SHA-256, but the *inner* hashes (`H(N)`, `H(g)`, `H(USERNAME)`) and the session key `K = SHA1(S)` remain **SHA-1** in every variant. Only the final proof digest changes with the plugin. This is the single most common mistake when adding `Srp256` support to a client that already spoke `Srp`.

5. **Fixed 1024-bit group.** Firebird ships exactly one group. There is no group negotiation, so the strength of the discrete-log problem underpinning SRP is capped at 1024 bits regardless of which hash the proof uses.

## What Srp256 improves

Firebird 3.0.0 shipped SRP using SHA-1 throughout. A later security review (documented in-tree in [`doc/README.SecureRemotePassword.html`](https://github.com/FirebirdSQL/firebird/blob/master/doc/README.SecureRemotePassword.html)) concluded, following [NIST SP 800-131A Rev. 1](https://doi.org/10.6028/NIST.SP.800-131Ar1) §9, that the **client proof** is a form of "Digital Signature Generation" for which SHA-1 is disallowed. The response, shipped in **Firebird 3.0.4** and the default ever since, was **`Srp256`**: a separate plugin that computes the client proof with **SHA-256**. The plugin registrations in [`SrpClient.cpp`](https://github.com/FirebirdSQL/firebird/blob/master/src/auth/SecureRemotePassword/client/SrpClient.cpp) actually cover `Srp`, `Srp224`, `Srp256`, `Srp384` and `Srp512`, the digest size being the only difference between them.

What Srp256 concretely improves, and what it does **not**:

- **Improves — proof integrity.** The proof is the value most like a signature over the exchange (`A`, `B`, salt, session key). Moving it to SHA-256 removes the SHA-1 collision/pre-image exposure that the review flagged as a path to recovering the shared session key — and hence the wire-encryption key — from a captured proof.
- **Improves — compliance.** It brings the one disallowed use of SHA-1 into line with NIST guidance, without a database migration: the **verifier, salt and user manager are unchanged**, so the same security database serves `Srp` and `Srp256` clients. The digest is a property of the *authentication exchange*, not of stored data.
- **Improves — defaults.** Since 3.0.4 the shipped config is `AuthServer = Srp256`, `AuthClient = Srp256, Srp, Legacy_Auth`, so new deployments get SHA-256 proofs automatically while remaining able to reach older servers.
- **Does not change — the session key.** `K = SHA1(S)` is still SHA-1 in `Srp256`. The review judged the session-key derivation an acceptable continued use of SHA-1; only the proof moved. So "Srp256" is precisely "SRP with a SHA-256 *client proof*", not "SRP with SHA-256 everywhere".
- **Does not change — the group.** Still 1024-bit `N`, `g = 2`. A stronger proof hash does not raise the discrete-log strength.
- **A downgrade caveat.** The in-tree document explicitly warns against deploying `Srp` (SHA-1) and `Srp256` together where an attacker can interfere: because the plugin is negotiated in the cleartext `op_connect`, an active man-in-the-middle could strip `Srp256` from the offered list and force the weaker SHA-1 proof. The mitigation is to not offer legacy `Srp` at all when both ends support `Srp256`.

## Wire encryption: from the session key to the cipher

Once authenticated, the client sends `op_crypt` naming a wire-crypt plugin and the key type `"Symmetric"`; this is the last cleartext packet. The session key `K` produced by SRP is handed to the plugin (`ICryptKey::setSymmetric` in `SrpClient.cpp`) and becomes the symmetric cipher key. Two plugins ship (`src/plugins/crypt/`):

- **Arc4** — RC4, with the 20-byte `K` used directly as the key. Each direction is an independent keystream. `samples/nodejs/srp-handshake.js` re-implements Firebird's `Cypher` (`src/plugins/crypt/arc4/Arc4.cpp`) in ~10 lines and completes an *encrypted* attach with it, proving the SRP session key really is the cipher key. (RC4 is disabled in modern OpenSSL, which is why the sample hand-rolls it rather than calling `node:crypto`.)
- **ChaCha** / **ChaCha64** — a modern stream cipher that **stretches** `K` with SHA-256 before use (`src/plugins/crypt/chacha/ChaCha.cpp`). This is fbclient's preferred plugin, which is why the C++ sample negotiates `ChaCha64` — and so does node-firebird 2.27, the pure-JavaScript driver behind [`query.js`](samples/nodejs/query.js), on a cipher implementation of its own. The visible difference between clients talking to the same server remains real elsewhere in this document: the hand-written `srp-handshake.js` offers only Arc4, by construction, and the pure-Rust, Go, Java and C# twins [below](#hands-on-samples-tests-and-debugging) each land where their own plugin list puts them.

The security relationship is worth stating plainly: the strength of the *encrypted channel* rests on the secrecy of `K`, and `K` is derived from the SRP exchange. That is the whole reason the SHA-1-in-the-proof issue was treated as important — a break in the proof threatens `K`, and a break in `K` threatens every byte of the session.

## The fetch batch, and the bugs that only exist past it

`op_fetch` carries a row count. The server answers at most that many
rows and then a zero-count marker, and the client asks again. It is the
protocol's flow control, and it has a property worth dwelling on: a
server that ignores the count is *correct on any result small enough to
fit one batch*.

That makes the batch boundary a place where bugs hide with unusual
effectiveness. A test with a handful of rows exercises exactly one
fetch, so the count never binds and the defect never shows. This project
found one that way — a windowed `SELECT` returning 5000 rows delivered
its entire result **six times over**, once per fetch, with no error at
all. Eighty-three window checks passed throughout, because every one of
them used a small fixture.

Two of its symptoms are worth separating, because they are what different
clients see:

- **A tolerant client sees duplicates.** `isql` prints whatever arrives,
  so the result was simply six concatenated copies — a wrong answer that
  looks like a working query.
- **A strict client hangs.** A driver that tracks the count it asked for
  against what arrived can deadlock instead, waiting for a boundary the
  server never sends. That is the same defect presenting as an
  infrastructure problem, and it will be debugged as one.

The general lesson is about test *shape* rather than test count. A suite
of many small cases and a suite of many large ones cover different
protocol surface, and the fetch boundary is invisible to the first no
matter how many cases it has. Anything that materialises a result — a
window fold, a sort, a grouped aggregate — should be tested past a batch
boundary at least once, and the assertion has to be the *multiplicity of
a row*, not the row count: a count check passes a duplicating server on
its first batch.

There is a related design point for a reimplementation. A materialised
result and a streamed one are two paths through the same protocol, and
whichever one a plan takes must still honour the count. When the two
paths compute something as order-sensitive as a window fold, they should
share one implementation rather than two that are kept in step by
review — because "fold, then sort" and "sort, then fold" give different
answers, and only one of them matches the engine.

## A cursor is consumed by its fetch

The batch section above is about a server that ignores the client's row
count. There is a second, subtler failure in the same place: a server
that answers a fetch *after* the cursor has already finished.

`op_fetch` can arrive once more than you expect. A client that has been
told "end of cursor" may still send another fetch — fbclient does, from
around 500 rows upward — and the server has to answer it. The correct
answer is zero rows and the same end status again. The dangerous answer
is to notice there is no active cursor, conclude the statement has not
started, and begin the scan afresh. The client then receives the entire
result a second time, with no error anywhere.

What makes this worth stating as a protocol point rather than an
implementation detail is the piece of state it turns on. "No cursor"
must not mean "not started". A cursor has three states, not two:
unopened, open, and **drained** — and the third has to survive until the
statement is re-executed or freed. Collapsing drained into unopened is
an easy thing to do when the natural implementation is to remove an
exhausted cursor from a map.

The same distinction has a mirror image, and a fix for one can create
the other. If instead you *keep* the exhausted cursor to remember it
finished, then a re-execute of the same statement must reset it — or the
second execution returns nothing at all. Both errors are silent, and
they are one line apart.

A practical note for anyone testing this: the two failure modes are not
equally visible to every client. A client that stops at the end status
never sends the extra fetch and so cannot see the duplication at all; a
client that sends it sees every row twice. Checking with the first kind
and concluding the server is correct is a mistake that is very easy to
make, because the row count comes back exactly right.

## Every object on a connection shares one id space

The protocol names things with small integers: a statement handle, a
transaction handle, a blob handle, a request handle. It is natural to
read those as four namespaces — a statement 5 and a request 5 being as
unrelated as house number 5 on two different streets. They are not. On a
Firebird connection there is **one** id space, and every kind of object
draws from it.

The engine allocates every id the same way, by scanning a single array
for the first free slot:

```cpp
template <typename T>
OBJCT get_id(T* object)
{
    // Reserve slot 0 so we can distinguish something from nothing.
    unsigned int i = 1;
    for (; i < port_objects.getCount(); ++i)
    {
        if (port_objects[i].isMissing())
            break;
    }
    port_last_object_id = setHandle(object, static_cast<OBJCT>(i));
    return port_last_object_id;
}
```

([`remote.h`](extern/firebird/src/remote/remote.h#L1602)) — and
`port_objects` is one array per port
([`remote.h:1356`](extern/firebird/src/remote/remote.h#L1356)) whose
element is an **untagged union** of every object kind, with typed access
guarded at read time:

```cpp
union { Rdb* rdb; Rtr* rtr; Rbl* rbl; Rrq* rrq; Rsr* rsr; } ptr;

template <typename R>
R* get(R* r)
{
    if (!r || !r->checkHandle())
        Firebird::status_exception::raise(Firebird::Arg::Gds(R::badHandle()));
```

([`remote.h:813`](extern/firebird/src/remote/remote.h#L813)) The client
keeps the same table, filling slot *n* with whatever the server said has
id *n*. So the id does not merely name an object — it **owns a slot**,
and the kind stored there is whatever most recently claimed it. The
engine can never produce a collision, because `get_id` skips occupied
slots regardless of kind. A server that allocates each kind from its own
counter can, and the client has no way to notice until it uses the slot.

### The failure this produces, and why it looks like the server's fault

[fire-crab](firebird-rust-conversion.md) minted request ids from their
own counter starting at 5, while statement ids ran 3, 4, 5, …. Nothing
goes wrong until both kinds are live at once. `isql`'s `SET
SQLDA_DISPLAY ON` supplies the occasion: to print a `CHARACTER` column's
charset *name*, the client compiles a BLR request over
`RDB$CHARACTER_SETS` and walks it. When that request was handed id 5
while the session's third statement held id 5, the client's slot 5 —
holding an `Rsr` — was overwritten with the walk's `Rrq`.

What happens next is worth following, because the symptom points at the
wrong machine. The next `op_execute` for statement 5 is encoded by
`xdr_sql_blr`, and the order of operations there is decisive:

```cpp
if (!xdr_cstring(xdrs, blr))     // the input-BLR length goes on the wire FIRST
    return FALSE;
...
statement = port->port_objects[statement_id];   // ...and the typed lookup comes after
```

([`protocol.cpp:1910`](extern/firebird/src/remote/protocol.cpp#L1910))
The lookup raises `isc_bad_req_handle` — the slot holds a request, not a
statement — and the encoder returns FALSE having *already written part
of the packet*. The client abandons its half-written send, and the
application sees:

```
Statement failed, SQLSTATE = 08006
Error writing data to the connection.
-send_packet/send
```

Every later statement on that connection fails the same way. The text
says "error writing data", and the failing write belongs to the
**client** — the server neither sent anything wrong nor failed to send
anything. A conversion reading that message will look at its own send
path, which is exactly where the bug is not.

Three properties of this defect class are worth carrying:

- **The trigger is arithmetic, not shape.** The rule is not "the third
  statement" or "a character result" — it is *"the first request id
  lands on a slot a live statement holds."* Prepending a `SHOW TABLES`,
  which compiles a request of its own, moves the failure one statement
  later. Any explanation that does not predict that shift is wrong.
- **The safe cases are safe for an asymmetric reason.** If the request
  takes the slot *before* a statement is allocated there, the statement
  simply overwrites a dead request and nothing breaks. Only
  request-after-statement is fatal, so the defect is invisible whenever
  the character-typed result comes first.
- **Only some clients can reach it at all.** A driver that never issues
  `op_compile` — node-firebird among them — cannot observe this
  whatever the server does. A test suite built on such a driver reports
  green on a server that destroys connections.

The correction is to treat the handle namespace as what it is: a
protocol-level contract rather than a server-internal detail. Whatever
the server hands out, of any kind, has to be unique per connection.

## An attach that cannot open the file says so at attach time

`op_attach` looks like the one operation where a server has nothing
interesting to decide: the client names a database, the server either
has it or does not. The interesting part is what "does not" means, and
when the client is told.

A server that answers `op_attach` with success and defers the failure to
the first statement is not merely being late. It is answering a
*different question* than the one asked, and clients ask this one for
reasons that have nothing to do with running SQL. `gbak` probes for a
target database **by attaching to it**: an attach that succeeds means
"occupied", an attach that fails means "free". A server whose attach
always succeeds therefore tells `gbak` that every path in the filesystem
is already a database, and `gbak -c` into a fresh path becomes
impossible — the client refuses with `database ... already exists. To
replace it, use the -REP switch` about a file that is not there. The
subsequent error the deferred failure produces (`invalid transaction
handle`) is about the wrong subject entirely.

The engine has three answers here, and it is worth seeing that they are
not three rules but one: **which syscall failed.**

| what the client named | what the engine answers |
|---|---|
| a missing path, a missing directory, a file it may not read | `isc_io_error` / `"open"` / *path* / `isc_io_open_err` / the OS text |
| a directory | `isc_io_error` / `"read"` / *path* / `isc_io_read_err` / `Is a directory` |
| a file that is neither | `isc_bad_db_format` / *path* |

The first two come from the same place. `PIO_open` posts the `open`
form when the `open(2)` fails
([`unix.cpp:685`](extern/firebird/src/jrd/os/posix/unix.cpp#L685)), and
`PIO_header` posts the `read` form when the header read fails
([`unix.cpp:549`](extern/firebird/src/jrd/os/posix/unix.cpp#L549)). A
directory is the case that shows the rule: on Linux a directory `open`s
perfectly well and fails at the first `read` with `EISDIR`, so the
engine calls it a *read* error without anything in it knowing what a
directory is. Only a file that survives both and still carries no header
the engine can decode is `isc_bad_db_format`.

That is a rule a converted implementation can follow without a table of
special cases: perform the open, then perform the read, and report
whichever one broke, with the OS's own message. Guessing from the path
("does it exist? is it a directory?") reproduces today's answers and
diverges on the next filesystem.

### The third line is interpreted on the server, not the client

The engine builds these vectors with `Arg::Unix(errno)`, which is status
tag `isc_arg_unix` (7) carrying a raw error number — a number that means
nothing on a client running a different operating system. It never
reaches the client in that form. The remote server's response path walks
the vector and passes through only the tags the protocol defines a
representation for; everything else it renders with `fb_interpret` and
pushes as `isc_arg_interpreted` (5), a plain string
([`server.cpp:6344`](extern/firebird/src/remote/server/server.cpp#L6344)):

```cpp
const int l = (p < bufferEnd) ? fb_interpret(p, bufferEnd - p, &old_vector) : 0;
if (l == 0)
    break;

new_vector.push(isc_arg_interpreted);
new_vector.push((ISC_STATUS)(IPTR) p);
```

So `No such file or directory` is text by the time it crosses the
socket, and a server written from scratch emits tag 5 with the string
rather than tag 7 with an errno — the wire form is what has to match,
not the engine's internal one.

## A reply with a hole in it is not an answer

`op_info_database` carries a list of item codes and returns a list of
answers. The tempting reading is that the reply is a *set* — the server
answers what it can, the client uses what it got. It is not. Some
clients index the reply positionally, and one of them is `libfbclient`
itself.

`isc_version()` asks for three items in one request
([`utl.cpp:134`](extern/firebird/src/yvalve/utl.cpp#L134)):

```cpp
static inline constexpr unsigned char info[] =
    { isc_info_firebird_version, isc_info_implementation, fb_info_implementation, isc_info_end };
```

It walks the reply filling three pointers, all initialised to null
([`utl.cpp:449`](extern/firebird/src/yvalve/utl.cpp#L449)) — and then,
outside the loop, dereferences two of them without a check
([`utl.cpp:506`](extern/firebird/src/yvalve/utl.cpp#L506)):

```cpp
UCHAR count = MIN(*versions, *implementations);
```

`implementations` is set only by `isc_info_implementation` (11) or, for
the pair count, nothing else. A server that answers item 103 and stays
silent about 11 hands back a reply the client cannot parse, and the
client does not survive reading it: `Segmentation fault (core dumped)`,
rc 139, `gbak`'s verbose output stopping mid-sentence at `backup version
is 12`. Nothing in the crash points at the info reply.

The protocol already has a way to say *no*. An item the server will not
serve is answered with `isc_info_error` — the item code and
`isc_infunk`, "information type inappropriate for object specified" —
and `isc_version()` handles that tag explicitly, with a comment naming
the exact scenario it was written for
([`utl.cpp:482`](extern/firebird/src/yvalve/utl.cpp#L482)):

```cpp
case isc_info_error:
    // old server does not understand fb_info_implementation
    break;
```

Note what the `default:` arm does with anything else: it raises `Invalid
info item`. Between the explicit refusal and the hard error there is no
room for silence, and that is the design. **Skipping an item is the one
answer the protocol has no encoding for**, because the client cannot
distinguish a missing item from an item it mis-parsed.

The general rule a server has to hold, then, is not "implement these
items" — no server implements all of them — but *never leave a hole*:
every requested item comes back either as its value or as
`isc_info_error`. It is also why the failure mode is so hard to trace
from the client end. Answering item 101 (`frb_info_att_charset`) with an
error rather than a value makes `isql` abandon the whole reply and print
`Pre IB V6 server only speaks SQL dialect 1` — a version complaint about
a charset question. Every symptom in this area names the wrong subject.

### The same reply is written three times

There is a second way to get `op_info_database` wrong, and it is not a
hole — it is a reply that is *complete* and still short.

`isc_info_firebird_version` looks like a scalar: the server's version
string. It is not. It is a counted **list**, and so is
`isc_info_implementation` beside it, because three different pieces of
software each add an entry on the packet's way to the caller. The engine
core answers its own — the "access method". The remote **server** merges
a second on top before the reply leaves the machine
([`server.cpp:4700`](extern/firebird/src/remote/server/server.cpp#L4700)):

```cpp
string version;
versionInfo(version);
info_db_len = MERGE_database_info(temp_buffer, buffer, buffer_length,
    DbImplementation::current.backwardCompatibleImplementation(), 4, 1,
    reinterpret_cast<const UCHAR*>(version.c_str()),
    reinterpret_cast<const UCHAR*>(this->port_host->str_data), protocol);
```

and the client's own remote interface merges a third when it arrives
([`client/interface.cpp:2109`](extern/firebird/src/remote/client/interface.cpp#L2109)),
with `class_ = 3` where the server passed 4. `MERGE_database_info`
([`merge.cpp:45`](extern/firebird/src/remote/merge.cpp#L45)) walks the
reply and appends one counted string to the version list and one
`(implementation, class)` pair to the implementation list, bumping each
count byte as it goes. That is why `SHOW VERSION` prints three lines from
what looks like one question.

The consequence for a server is a rule with no obvious source: **answer
for your own merge level and the core's, and make the two counts equal.**
`isc_version()` reads `MIN(*versions, *implementations)` and then walks
*both* lists that many times
([`utl.cpp:506`](extern/firebird/src/yvalve/utl.cpp#L506)), so a count
that is too low does not fail — it silently truncates the banner. The
list a client sees is the list it was told to expect, and nobody
validates the two against each other.

### The protocol version travels as text

The entry the remote server adds is not a copy of the core's. It is
built by `rem_port::versionInfo`
([`remote.cpp:1515`](extern/firebird/src/remote/remote.cpp#L1515)) from a
string the port has been carrying since the handshake — because
`inet.cpp` rewrites it the moment the protocol is settled
([`inet.cpp:836`](extern/firebird/src/remote/inet.cpp#L836)):

```cpp
temp.printf("%s/P%d", port->port_version->str_data,
            port->port_protocol & FB_PROTOCOL_MASK);
```

then `versionInfo` appends `:` with `C` for wire crypt and `Z` for
compression. The result is the familiar tail: `.../tcp (host)/P20:C`.

This is worth dwelling on, because a client reads it *as data*. `gbak`
needs to know which protocol it negotiated, in order to decide whether
the server can take a restore through the batch API or must be fed the
older BLR store requests. It does not ask. It scans the version string
for the literal `")/P"` and takes the integer that follows
([`restore.epp:857`](extern/firebird/src/burp/restore.epp#L857)):

```cpp
const char* pm = ")/P";
const char* pp = strstr(text, pm);
if (pp)
{
    pp += strlen(pm);
    *version = atoi(pp);
}
```

If the marker is absent the variable keeps its initial `0` — and zero is
not "unknown", it is the value `restore.epp` uses for *embedded*
([`restore.epp:14071`](extern/firebird/src/burp/restore.epp#L14071)). A
server that negotiates protocol 20 but omits the tail is therefore read
as an in-process engine with no wire at all, and the restore silently
takes a different and much older code path.

Two general points fall out of this, and they are the same point twice.
A field whose value is only ever *parsed out of a human-readable string*
is a protocol field with no schema, and the failure mode when it is
missing is not an error but a **wrong default**. And a server's job here
is not to describe itself: it is to occupy the exact position in a list
that a client's arithmetic already assumes it occupies.

## A request is a co-routine

Everything above treats a statement as a round trip: the client asks,
the server answers, and whatever the server was doing is over by the
time the reply leaves. The legacy request API — `op_compile`,
`op_start*`, `op_send`, `op_receive` — is not shaped that way, and the
difference is not a detail of an old interface. It is the one place in
the protocol where **the server keeps a program suspended between
packets and the client decides what it does next.**

GPRE, Firebird's embedded-SQL preprocessor, compiles

```sql
FOR X IN RDB$DATABASE
    MODIFY X USING X.RDB$CHARACTER_SET_NAME = :name; END_MODIFY
END_FOR
```

into BLR whose body is a loop the *client* drives:

```
blr_for ( RDB$DATABASE, context 0 )
  blr_send 0 { 1, X.RDB$CHARACTER_SET_NAME }   -- here is the row
  blr_label 0
    blr_loop
      blr_select
        blr_receive 2 -> blr_leave 0           -- "I am done"
        blr_receive 1 -> blr_modify 0 -> 1 {…} -- "write this"
blr_send 0 { 0 }                               -- end of stream
```

`blr_select` is the verb that makes this a co-routine. It has no
condition. It parks, and the branch that runs is chosen by **which
message number the client sends next** — resolved not where the request
stopped but inside `EXE_send`, which scans the branches for the number
that arrived and points the request at that one
([`exe.cpp:936`](extern/firebird/src/jrd/exe.cpp#L936)).

### The engine keeps no stack across the gap

The natural way to write an interpreter for that tree is recursion, and
recursion is exactly what cannot survive here: between the `blr_send`
and the client's reply there is a socket read, and a suspended C++ (or
Rust) call stack cannot span it.

The engine's answer is a trampoline. `EXE_looper` holds no stack at all
— every node returns the next node to run, and a node that must block
sets a flag and returns *itself*
([`exe.cpp:1746`](extern/firebird/src/jrd/exe.cpp#L1746)):

```cpp
while (node && !(request->req_flags & req_stall))
{
    ...
    node = node->execute(tdbb, request, &exeState);
}
```

The whole resumable state is five fields on the request: what it is doing
(`req_operation`), where to resume (`req_next`), which message it is
parked on (`req_message`), the stall and unwind flags (`req_flags`), and
the label a `blr_leave` is unwinding to (`req_label`)
([`req.h:418`](extern/firebird/src/jrd/req.h#L418)). Everything else —
the open cursor, the record buffers — hangs off the request block, not
off any thread's stack.

`EXE_send` and `EXE_receive` are then mirror images, and both begin by
*driving the request forward to the state they need*:

| the client did | the engine runs until | and if it finds the other |
|---|---|---|
| `op_send` | `req_operation == req_receive` | `isc_req_sync`, "Request expected to receive but need to send" |
| `op_receive` | `req_operation == req_send` | `isc_req_sync`, "Request expected to send but need to receive" |

A message number no parked `blr_select` offers is a bare `isc_req_sync`
with no text at all ([`exe.cpp:955`](extern/firebird/src/jrd/exe.cpp#L955));
a body of the wrong length is `isc_port_len` carrying both the length
given and the length expected. The three failures are worth separating,
because they say three different things: *you and I disagree about whose
turn it is*, *you named a branch I do not have*, and *you named a branch
I do have and then sent the wrong shape*.

### One opcode, two directions

`op_send` is opcode 25 travelling **both ways**. The server tags a
message it is delivering with it; the client uses it to push a message
*into* a stalled request. A server that has never suspended a program has
no reason to implement the inbound half, and will not discover the
omission by testing — nothing it can run will ever provoke one.

Two fields of that inbound packet are traps. Its transaction field is
never set by the client and never read by the engine: a request runs
under the transaction pinned when it *started*
(`TRA_attach_request`), so a server that helpfully switches to the handle
in the packet will retarget the write to whatever stale value was left in
the client's reused buffer. And the message body is laid out per the
message number the packet names — not message 0. Confusing a
`cstring(253)` (a four-byte length, then bytes, padded to four) with a
flat four-byte `short` does not produce a wrong value; it consumes the
wrong number of bytes, and the next read lands in the middle of the
following packet.

That is the general shape of the hazard in this API. The read-only half
of it — `isql`'s `SHOW` commands, which compile a request, start it, and
drain rows — exercises none of these paths, because such a program never
parks. A server can pass every test built on `SHOW` and still be unable
to run the second kind of program at all.

## Protocol comparison: PostgreSQL and MySQL

Firebird, PostgreSQL and MySQL all put a binary request/response protocol over a raw TCP socket, but they made different decisions at every layer — framing, who speaks first, how authentication works, and (most tellingly) whether confidentiality is part of the database protocol or delegated to TLS underneath it. This section compares the three, so the Firebird handshake above has a frame of reference. It complements the storage-and-engine comparison in [architecture-comparison.md](architecture-comparison.md); here the subject is strictly *the bytes on the wire*.

### PostgreSQL: the frontend/backend protocol (v3.0)

PostgreSQL's [frontend/backend protocol](https://www.postgresql.org/docs/current/protocol.html) frames every message as a **1-byte type code** + **Int32 length** (big-endian, counting itself) + payload — with one exception: the opening **StartupMessage** has no type byte, because at that point the server does not yet know the protocol version. The client speaks first.

```mermaid
sequenceDiagram
    participant C as Client (libpq)
    participant S as Backend process

    opt TLS
        C->>S: SSLRequest
        S-->>C: 'S' (willing) / 'N'
        Note over C,S: TLS handshake, then everything below is inside TLS
    end
    C->>S: StartupMessage [proto 3.0 — user, database, params]  (no type byte)
    S-->>C: AuthenticationSASL [SCRAM-SHA-256]
    C->>S: SASLInitialResponse [client-first: nonce]
    S-->>C: AuthenticationSASLContinue [server nonce, salt, iterations]
    C->>S: SASLResponse [client proof]
    S-->>C: AuthenticationSASLFinal [server signature] + AuthenticationOk
    S-->>C: BackendKeyData + ParameterStatus* + ReadyForQuery
    Note over C,S: Simple query
    C->>S: Query 'Q' ["SELECT ..."]
    S-->>C: RowDescription + DataRow* + CommandComplete + ReadyForQuery
    Note over C,S: Extended query (prepared)
    C->>S: Parse + Bind + Describe + Execute + Sync
    S-->>C: ParseComplete + BindComplete + RowDescription + DataRow* + CommandComplete + ReadyForQuery
```

Two points bear on the Firebird comparison. First, **authentication is SASL [SCRAM-SHA-256](https://www.postgresql.org/docs/current/sasl-authentication.html)** ([RFC 5802](https://www.rfc-editor.org/rfc/rfc5802)/[RFC 7677](https://www.rfc-editor.org/rfc/rfc7677)) since PostgreSQL 10. Like Firebird's SRP, SCRAM is a challenge-response scheme in which the cleartext password never crosses the wire and the server stores only a salted derivation — but unlike SRP it is *not* a full PAKE: SCRAM does not by itself establish a shared secret usable to encrypt the channel, and it relies on channel binding to TLS to resist man-in-the-middle attacks. Second, and consequently, **PostgreSQL has no wire-encryption of its own**: confidentiality is TLS, negotiated *before* the StartupMessage via the typeless SSLRequest probe. Where Firebird's `op_crypt` turns the SRP session key into an Arc4/ChaCha key inside the protocol, PostgreSQL layers the entire protocol inside TLS and keeps encryption out of the message grammar.

The **extended query protocol** (Parse/Bind/Describe/Execute/Sync) is the direct analogue of Firebird's `op_prepare_statement` → `op_execute` → `op_fetch` DSQL sequence, and it enables the same things: server-side prepared statements, binary parameter binding, and — via omitting `Sync` between steps — pipelining.

### MySQL: the client/server protocol

MySQL frames every packet as a **3-byte little-endian payload length** + **1-byte sequence number** + payload ([MariaDB KB, "0 - Packet"](https://mariadb.com/kb/en/0-packet/)). The 3-byte length caps a single packet at 16 MiB − 1; larger payloads are split across consecutive packets and reassembled, and the sequence number (reset to 0 at the start of each command) lets both sides detect a lost or out-of-order packet. It is the only one of the three protocols that is **little-endian** and the only one where the **server speaks first**.

```mermaid
sequenceDiagram
    participant C as Client
    participant S as mysqld (thread per connection)

    S-->>C: Initial Handshake (HandshakeV10) [server version, capabilities, auth-plugin name + nonce]
    C->>S: HandshakeResponse [username, auth response, capability flags, (optional TLS switch)]
    opt caching_sha2_password fast path fails
        S-->>C: AuthMoreData [request full auth]
        C->>S: password over TLS or via RSA-encrypted exchange
    end
    S-->>C: OK packet
    Note over C,S: Text command
    C->>S: COM_QUERY (0x03) ["SELECT ..."]
    S-->>C: column count + column defs + EOF + row packets + OK/EOF
    Note over C,S: Prepared statement
    C->>S: COM_STMT_PREPARE (0x16) ["SELECT ... ?"]
    S-->>C: STMT_PREPARE_OK [statement id, param/column metadata]
    C->>S: COM_STMT_EXECUTE (0x17) [statement id, bound params]
    S-->>C: binary result set
```

The MySQL handshake inverts Firebird's opening move: the server immediately sends a greeting (`HandshakeV10`) carrying its capabilities and the authentication plugin it wants to use, and the client answers. The default plugin since MySQL 8.0 is **`caching_sha2_password`**, a SHA-256 challenge-response with a server-side cache of verified credentials for a fast path; its slow path (cache miss) transmits the password and therefore *requires* either TLS or an RSA-encrypted exchange — again, confidentiality is delegated to TLS, which MySQL negotiates by the client setting a capability flag in its handshake response and switching to TLS mid-handshake. As in PostgreSQL, there is no protocol-native symmetric cipher keyed by the auth exchange the way Firebird's `op_crypt` is.

Command execution splits into a **text protocol** (`COM_QUERY`, immediate, results as text) and a **binary/prepared protocol** (`COM_STMT_PREPARE` → `COM_STMT_EXECUTE`, results in a binary row format) — the same immediate-vs-prepared split Firebird expresses with `op_exec_immediate` versus the allocate/prepare/execute opcodes.

### Side by side

| Dimension | **Firebird** | **PostgreSQL** | **MySQL** |
|---|---|---|---|
| Default port | 3050 | 5432 | 3306 |
| Frame | 4-byte opcode + XDR fields | 1-byte type + Int32 length | 3-byte length + 1-byte sequence |
| Byte order | Big-endian (XDR) | Big-endian | **Little-endian** |
| Who speaks first | **Client** (`op_connect`) | Client (StartupMessage) | **Server** (HandshakeV10) |
| Version negotiation | Client offers a *list* of protocol versions; server picks | Client states one version in StartupMessage | Capability bit-flags exchanged in handshake |
| Default authentication | **SRP-6a** (`Srp256`, SHA-256 proof) — a PAKE | **SCRAM-SHA-256** (SASL) | **caching_sha2_password** (SHA-256 challenge/cache) |
| Password on the wire | Never | Never | Never on fast path; on slow path only under TLS/RSA |
| Auth yields a session key? | **Yes** — SRP `K` | No (SCRAM proof only) | No |
| Confidentiality | **Protocol-native**: `op_crypt` Arc4/ChaCha keyed by `K` | **TLS** (SSLRequest before startup) | **TLS** (capability flag mid-handshake) |
| Immediate query | `op_exec_immediate` | Query `'Q'` (simple) | `COM_QUERY` (0x03) |
| Prepared query | `op_allocate_statement`/`op_prepare_statement`/`op_execute`/`op_fetch` | Parse/Bind/Describe/Execute/Sync | `COM_STMT_PREPARE`/`COM_STMT_EXECUTE` |
| Pipelining | Deferred (lazy-send) packets | Yes (omit `Sync`) | Limited (pipelining via multi-statements/scripts) |
| Query cancellation | `op_cancel` (async, same connection) | CancelRequest on a **new** connection (BackendKeyData) | `COM_PROCESS_KILL` / KILL on another connection |
| Reference | [`src/remote/protocol.h`](https://github.com/FirebirdSQL/firebird/blob/master/src/remote/protocol.h) | [protocol docs](https://www.postgresql.org/docs/current/protocol.html) | [MariaDB KB](https://mariadb.com/kb/en/clientserver-protocol/) / [MySQL internals](https://dev.mysql.com/doc/dev/mysql-server/latest/PAGE_PROTOCOL.html) |

### What the contrasts reveal

The single most distinctive Firebird decision is that **encryption is part of the database protocol, keyed by authentication**, whereas PostgreSQL and MySQL treat the wire as a dumb pipe and wrap it in TLS. This is a direct consequence of lineage: SRP is a *password-authenticated key exchange*, so Firebird got a shared secret "for free" from logging in and built its cipher on top of it — no certificate authority, no TLS stack, encryption available the instant authentication succeeds. The cost is that the cipher's strength is bounded by the SRP exchange (the fixed 1024-bit group and, historically, the SHA-1 proof — exactly the concern that produced `Srp256`), and that Firebird maintains its own crypto plugins rather than inheriting a hardened TLS library's. PostgreSQL and MySQL pay the operational cost of TLS (certificates, configuration) but inherit its maturity and its independence from the authentication method.

The other decisions are more matters of style than substance: big- versus little-endian, client-first versus server-first, a version *list* versus a single version or capability flags. All three converged on the same two-tier query model — an immediate text path and a prepared binary path — because both are genuinely useful, and all three now offer some form of pipelining to hide round-trip latency. The authentication schemes have also converged in spirit: Firebird SRP (2011), PostgreSQL SCRAM (2017) and MySQL `caching_sha2_password` (2018) are all salted, challenge-response, password-never-on-the-wire designs that replaced older hashed-password or cleartext mechanisms — arriving at similar security goals by different cryptographic routes.

## Worked examples

All four samples talk to the same server; the two Node samples live in [`samples/nodejs/`](samples/nodejs/), the two C++ samples in [`samples/`](samples/).

### Node.js, high level — [`samples/nodejs/query.js`](samples/nodejs/query.js)

Uses the pure-JavaScript [`node-firebird`](https://github.com/hgourvest/node-firebird) driver, which implements the wire protocol itself (no `fbclient`). Real output against Firebird 6:

```text
engine version : 6.0.0
protocol       : TCPv4
wire crypt     : ChaCha64
authenticated  : SYSDBA
employee 2: Robert Nelson
employee 4: Bruce Young
employee 5: Kim Lambert
```

> **Charset gotcha.** The sample passes `encoding: 'NONE'` deliberately. The stock `employee.fdb` is a charset-`NONE` database, and with the default `encoding: 'UTF8'` node-firebird 2.11 failed a `SELECT` of any single-byte-charset text column longer than `length/4` characters with a spurious server-side `string right truncation` — the driver declares the column's native byte length while the connection charset makes the engine treat that buffer as holding only `floor(bytes/4)` UTF-8 characters. Filed upstream as [hgourvest/node-firebird#422](https://github.com/hgourvest/node-firebird/issues/422). The README of node-firebird 2.27 lists it as fixed (declared fetch lengths are widened per the charset-width ratio), and re-verified here: `first_name`/`last_name` of `employee` now select cleanly over a `UTF8` attachment. The sample keeps `encoding: 'NONE'` because that is the database's own charset.

### Node.js, from scratch — [`samples/nodejs/srp-handshake.js`](samples/nodejs/srp-handshake.js)

No dependencies: `BigInt`, `node:crypto` and `net` only. It performs `op_connect` → `op_cond_accept` → `op_cont_auth` → `op_crypt` → `op_attach`, printing every SRP value. Real output (note `K` beginning `00`, the leading-zero edge case discussed above):

```text
server replied op 98 (op_cond_accept):
  protocol version 20, architecture 1, packet type 3
  plugin Srp256, authenticated=0
[SRP] session key K=SHA1(S) = 00cada381d31e97c1d43f705dd196eab86cb9ea3 (SHA-1 even in Srp256!)
[SRP] proof M (SHA-256)     = e8e0b25f8d949986f57ff6ff532220cf3fa8cdde53240d79450796906ffa9122

authentication ACCEPTED — no password ever crossed the wire
wire encryption ON (Arc4 keyed by K) — the session key doubles as the cipher key
attached to 'employee' over the encrypted channel, attachment handle 0
detached. bye
```

This is the most direct way to *see* the protocol: it negotiates protocol 20 with a Firebird 6 server, authenticates with `Srp256`, and turns on `Arc4` encryption keyed by the derived session key.

### C++, high level — [`samples/protocol_client.cpp`](samples/protocol_client.cpp)

The OO-API counterpart to `query.js`: `fbclient` does the handshake, the sample reports what was negotiated. Note the different wire-crypt plugin:

```text
attached to inet://localhost/employee
engine version : 6.0.0
protocol       : TCPv4
wire crypt     : ChaCha64
authenticated  : SYSDBA
detached. bye
```

### C++, full round-trip — [`samples/client_test.cpp`](samples/client_test.cpp)

The original sample from the main paper: create/attach, DDL, insert, cursor fetch through the OO API. See [`samples/README.md`](samples/README.md) for build and run instructions for all four.

## Client implementations (Node.js / TypeScript and others)

Two fundamentally different approaches appear among Firebird clients, and the Node ecosystem happens to contain one of each:

- **Re-implement the wire protocol** in the host language (no `fbclient` dependency). Portable and dependency-free, at the cost of tracking protocol changes by hand.
  - [`node-firebird`](https://github.com/hgourvest/node-firebird) ([npm](https://www.npmjs.com/package/node-firebird)) — pure JavaScript; the driver used by `query.js`. Its `lib/wire/` directory is a readable, complete implementation of everything in this document, and its `lib/srp.js` carries instructive comments about the SRP deviations above.
- **Wrap `fbclient`** through a native binding. Inherits protocol support, encryption and plugins automatically; requires the client library to be installed.
  - [`node-firebird-driver-native`](https://www.npmjs.com/package/node-firebird-driver-native) + [`node-firebird-driver`](https://www.npmjs.com/package/node-firebird-driver) — **TypeScript**, in the [`asfernandes/node-firebird-drivers`](https://github.com/asfernandes/node-firebird-drivers) monorepo, maintained by a Firebird core developer; a thin, typed layer over the OO API used here in C++.

Other languages, for reference:

- [Jaybird](https://github.com/FirebirdSQL/jaybird) — the Firebird JDBC driver (Java); another from-scratch wire-protocol implementation, with extensive protocol notes in its source.
- [firebirdsql](https://github.com/nakagami/firebirdsql) — the Go `database/sql` driver; a from-scratch wire-protocol implementation (protocols 10–19, Srp256, ChaCha64) that also speaks the Services API and events; used by the Go samples.
- [`firebird-driver`](https://pypi.org/project/firebird-driver/) ([`FirebirdSQL/python3-driver`](https://github.com/FirebirdSQL/python3-driver)) — the official Python driver, a `ctypes` wrapper over `fbclient`.

## Hands-on: samples, tests and debugging

This document's samples are the four programs of the [Worked examples](#worked-examples) above; every output shown there was re-verified against the live Firebird 6 server. This section adds the build/run recipes, a syscall-level view of the handshake, and where to set breakpoints in the client library's send path.

### C++ sample — [`samples/protocol_client.cpp`](samples/protocol_client.cpp)

`fbclient` runs the entire [connection lifecycle](#the-connection-lifecycle) — `op_connect` with the version list, `op_cond_accept`, the `Srp256` exchange, `op_crypt` — and the sample then asks the attachment, via `isc_info_*` items, what was actually negotiated: the protocol, the wire-crypt plugin and the authenticated user.

```sh
cmake -B build samples && cmake --build build
./build/protocol_client            # default: inet://localhost/employee
```

Verified output (re-run for this section):

```text
attached to inet://localhost/employee
engine version : 6.0.0
protocol       : TCPv4
wire crypt     : ChaCha64
authenticated  : SYSDBA
detached. bye
```

### fb-cpp sample — [`samples/fb-cpp/protocol.cpp`](samples/fb-cpp/protocol.cpp)

The same negotiated-session report through [fb-cpp](https://github.com/asfernandes/fb-cpp) (vendored at [`extern/fb-cpp`](extern/fb-cpp)), the modern C++20 wrapper over the OO API. The instructive diff is on both sides of the call: the DPB the OO-API sample assembles with `IXpbBuilder` becomes an `AttachmentOptions` builder (`defaultOptions().setConnectionCharSet("NONE")`), and where that sample hand-decodes each `RDB$GET_CONTEXT` answer out of the fetch buffer (2-byte length prefix, trailing blanks), here every answer is one `att.queryScalar<std::string>(...)` returning `std::optional` — with `value_or("(none)")` standing in for the NULL that `WIRE_CRYPT_PLUGIN` reports on an unencrypted connection. The `Attachment` constructor still runs the entire `op_connect` / `Srp256` / `op_crypt` handshake through fbclient; nothing changes on the wire.

```sh
cmake -B build samples && cmake --build build   # needs libboost-dev + libboost-filesystem-dev
./build/fbcpp_protocol
```

Verified: output matches the OO-API sample line for line — engine version `6.0.0`, protocol `TCPv4`, wire crypt `ChaCha64`, authenticated `SYSDBA`.

### JavaScript samples — [`samples/nodejs/query.js`](samples/nodejs/query.js) and [`samples/nodejs/srp-handshake.js`](samples/nodejs/srp-handshake.js)

`query.js` (`cd samples/nodejs && node query.js`) is the same report through node-firebird — re-verified with node-firebird 2.27, which now negotiates **ChaCha64** (`wire crypt     : ChaCha64`; the engine records the attachment as `P20`), the same cipher fbclient picks, where the 2.11 release this document was first written against ended up on Arc4. The two-clients-one-server contrast discussed [above](#wire-encryption-from-the-session-key-to-the-cipher) now belongs to the second sample. `srp-handshake.js` (`node srp-handshake.js`) is the from-scratch implementation: on re-run it again negotiated protocol 20 and plugin `Srp256` and attached over Arc4, but every SRP value differed from the transcript in [Worked examples](#worked-examples) — `a` and `b` are random per session, so `A`, `B`, `u`, `S`, `K` and the proof `M` are session-specific (this run's `K` did *not* start with `00`; the captured one did, which is exactly the 1-in-256 edge case of [deviation 2](#how-firebirds-srp-differs-from-the-papers)).

### Rust sample — [`samples/rust/src/bin/protocol.rs`](samples/rust/src/bin/protocol.rs)

One program, both kinds of client. [rsfbclient](https://github.com/fernandobatels/rsfbclient), Rust's Firebird client (`cd samples/rust && cargo run --bin protocol`), ships two interchangeable backends, and the sample attaches through each in turn and asks `MON$ATTACHMENTS` what was negotiated: the **native** backend loads libfbclient — the very library the C++ samples link, so its attachment is the Remote provider's handshake — while `rsfbclient::builder_pure_rust()` selects **rsfbclient-rust**, the crate's own wire-protocol implementation (XDR-encoded `op_connect`/`op_attach` packets, protocol versions 10–16 and 19, Srp with SHA-1 and Srp256 with SHA-256 client proofs, Arc4 wire encryption) with no fbclient anywhere in the call path — an independent re-implementation in the same spirit as node-firebird's, but switchable against the reference client without changing the program.

Verified: same server, same `SYSDBA`, same `Srp256` — but the native attachment reports wire protocol `P20`, wire crypt `ChaCha64` and client version `LI-T6.0.0.2076 Firebird 6.0 fd83f03`, while the pure-Rust attachment reports `P19`, `Arc4` and no client version string at all: the version-list negotiation meeting each client where it stands, recorded by the engine itself.

### Free Pascal sample — [`samples/fpc/protocol.pas`](samples/fpc/protocol.pas)

The same negotiated-session report through [fbintf](https://github.com/MWASoftware/fbintf) (vendored at [`extern/fbintf`](extern/fbintf)), MWA Software's Firebird Pascal API — the layer under IBX — behind COM-style reference-counted interfaces (`make -C samples/fpc bin/protocol && samples/fpc/bin/protocol`). Where node-firebird and rsfbclient-rust re-implement the wire protocol in their own languages, fbintf has no wire implementation at all: it ships bindings for both the legacy 2.5 API and the 3.0+ OO API, picks at load time (`FirebirdAPI.GetImplementationVersion`, `HasMasterIntf`), and drives libfbclient — the very library the C++ twins link — so its handshake *is* the Remote provider's. The sample asks `MON$ATTACHMENTS` what was negotiated, then reads the same facts client-side off `IAttachment` without a query: `GetRemoteProtocol`, `GetAuthenticationMethod`, `GetSecurityDatabase`, `GetODSMajorVersion`.

Verified: `fbintf 1.4.9 loaded libfbclient 6.0 -> Firebird 3+ OO API selected (HasMasterIntf = TRUE)`, and the engine records the identical session the C++ clients get — `Srp256`, wire protocol `P20`, wire crypt `ChaCha64`, client version `LI-T6.0.0.2076 Firebird 6.0 fd83f03` — where the pure-Rust re-implementation above sits at protocol 19 and Arc4 (node-firebird 2.27 reaches `P20` and `ChaCha64` too, but on its own JavaScript code). The `IAttachment` echo agrees: `TCPv4`, `Srp256`, security database `Default`, ODS major 14.

### Python sample — [`samples/python/protocol.py`](samples/python/protocol.py)

The same negotiated-session report through [firebird-driver](https://github.com/FirebirdSQL/python3-driver), the FirebirdSQL project's own Python driver (`python3 samples/python/protocol.py`). On the [driver-strategy](client-apis-and-drivers.md#two-ways-to-build-a-driver) axis it stands with fbintf, not with node-firebird or rsfbclient-rust: it has no wire implementation at all, only `ctypes` bindings of libfbclient's OO API, so the one `connect()` call hands the whole `op_connect` / `Srp256` / `op_crypt` handshake to the Remote provider the C++ twins use — and the engine records an identical session. The sample prints the C++ sample's four `SYSTEM`-context answers, then the Free Pascal twin's `MON$ATTACHMENTS` row, then a client-side view no other twin shows: `con.info.firebird_version` (the `isc_info_firebird_version` item) returns one version line *per layer the request crossed* — the engine, then the server's and the client's Remote layers, each stamped with transport, host and the negotiated protocol version (`/tcp (host)/P20`).

Verified output:

```text
attached to inet://localhost/employee
engine version : 6.0.0
protocol       : TCPv4
wire crypt     : ChaCha64
authenticated  : SYSDBA

MON$ATTACHMENTS, as the server recorded the handshake:
   auth method    : Srp256   <- SRP proof, password never sent
   wire protocol  : P20   <- highest version both sides speak
   wire crypt     : ChaCha64   <- keyed from the SRP session key
   client version : LI-T6.0.0.2182 Firebird 6.0 3e1aacb

the client side, without a query (isc_info_firebird_version):
   LI-T6.0.0.2182 Firebird 6.0 3e1aacb
   LI-T6.0.0.2182 Firebird 6.0 3e1aacb/tcp (DESKTOP-7TOU7BU)/P20:C
   LI-T6.0.0.2182 Firebird 6.0 3e1aacb/tcp (DESKTOP-7TOU7BU)/P20:C
detached. bye
```

Protocol `P20` and `ChaCha64`, as for the C++ and Pascal clients, where the pure-Rust re-implementation sits at protocol 19 with Arc4 (the pure-JavaScript one, node-firebird 2.27, negotiates `P20` and `ChaCha64` as well).

### Go sample — [`samples/go/protocol/main.go`](samples/go/protocol/main.go)

The same negotiated-session report through [firebirdsql](https://github.com/nakagami/firebirdsql), the Go driver behind `database/sql` (`cd samples/go && go run ./protocol`). On the [driver-strategy](client-apis-and-drivers.md#two-ways-to-build-a-driver) axis it stands with node-firebird and rsfbclient-rust, not with fbintf or firebird-driver. Everything in this document is its own Go code: `op_connect` with a version list of protocols 10–19, `op_cond_accept`, Srp256/Srp/Legacy_Auth, and `op_crypt` with ChaCha64/ChaCha/Arc4. The engine records **`P19`** with **`ChaCha64`** — one protocol version behind node-firebird 2.27 (`P20`, `ChaCha64`) and level with rsfbclient-rust, which also sits at P19 but with Arc4. MON$CLIENT_VERSION carries the driver's own name, `firebirdsql-go/v0.9.21`. The client side of the same facts comes from the driver connection through `sql.Conn.Raw` (`ProtocolVersion()`, `WireCipher()`).

Because the handshake is the driver's code, the DSN steers it:

- **`wire_crypt_plugin=Arc4`** narrows the cipher list, and the engine records the downgrade to `Arc4`.
- **`auth_plugin_list=Srp`** offers only the SHA-1 proof, and the attach is *refused* because this server's `AuthServer` is `Srp256` alone (as `RDB$CONFIG` reports). Whether the [SHA-1 downgrade](#what-srp256-improves) in the first exercise below can succeed is decided by the server's `AuthServer` list, not by the client.

Verified output (the second session trimmed to its differing lines):

```text
== default DSN: firebirdsql's preferences ==
attached to employee
engine version : 6.0.0
protocol       : TCPv4
wire crypt     : ChaCha64
authenticated  : SYSDBA
MON$ATTACHMENTS, as the server recorded the handshake:
   auth method    : Srp256
   wire protocol  : P19
   wire crypt     : ChaCha64
   client version : firebirdsql-go/v0.9.21
the client side, from the driver: protocol 19, cipher ChaCha64

== wire_crypt_plugin=Arc4: the client narrows the cipher list ==
...
   wire crypt     : Arc4
the client side, from the driver: protocol 19, cipher Arc4

== auth_plugin_list=Srp: the client offers only the SHA-1 proof ==
attach refused : Error occurred during login, please check server firebird.log for details
detached. bye
```

The protocol is P19 rather than the native clients' P20, because the version list belongs to the client: firebirdsql 0.9.21 offers versions up to 19.

### Java sample — [`samples/java/src/main/java/fbsamples/Protocol.java`](samples/java/src/main/java/fbsamples/Protocol.java)

The same negotiated-session report through [Jaybird](https://github.com/FirebirdSQL/jaybird), the FirebirdSQL JDBC driver (`cd samples/java && mvn -q compile exec:exec -Dsample=Protocol`). On the [driver-strategy](client-apis-and-drivers.md#two-ways-to-build-a-driver) axis its default PURE_JAVA protocol stands with firebirdsql. Everything in this document is Java code there: `op_connect` with versions up to 19, `op_cond_accept`, Srp256/Srp/Legacy_Auth, `op_crypt`, and zlib compression. The engine records **`P19`** like the Go driver, but the cipher is **`ChaCha`**, the 32-bit-counter variant. Jaybird 6.0.6 implements `ChaCha` and `Arc4` but not `ChaCha64`. `MON$CLIENT_VERSION` carries the driver's name, `Jaybird jaybird-6.0.6`. Jaybird also keeps the client's view of the session, the `isc_info_firebird_version` lines whose `/P19:C` suffix gives the negotiated protocol and the crypt flag. It has fewer lines than `libfbclient`'s, because the client side adds no Remote layer of its own.

The handshake is the driver's code, so connection properties steer it:

- **`wireCompression=true`** adds zlib on top of the cipher. The engine records `MON$WIRE_COMPRESSED = true` and the suffix becomes `P19:CZ`.
- **`authPlugins=Srp`** offers only the SHA-1 proof, and the attach is refused, as for the Go twin, because this server's `AuthServer` is `Srp256` alone.
- **`wireCrypt=DISABLED`** is refused because the server's `WireCrypt` is `Required`.

Jaybird has no property for choosing the cipher, so the Go twin's `Arc4` downgrade has no equivalent here.

Verified output (the compressed session trimmed to its differing lines):

```text
== default properties: Jaybird's preferences ==
attached to jdbc:firebird://localhost/employee
engine version : 6.0.0
protocol       : TCPv4
wire crypt     : ChaCha
authenticated  : SYSDBA
MON$ATTACHMENTS, as the server recorded the handshake:
   auth method    : Srp256
   wire protocol  : P19
   wire crypt     : ChaCha
   compressed     : false
   client version : Jaybird jaybird-6.0.6
the client side (isc_info_firebird_version, kept by Jaybird):
   LI-T6.0.0.2182 Firebird 6.0 3e1aacb
   LI-T6.0.0.2182 Firebird 6.0 3e1aacb/tcp (DESKTOP-7TOU7BU)/P19:C
   -> protocol 19, encrypted true, compressed false

== wireCompression=true: zlib on top of the cipher ==
...
   compressed     : true
...
   LI-T6.0.0.2182 Firebird 6.0 3e1aacb/tcp (DESKTOP-7TOU7BU)/P19:CZ
   -> protocol 19, encrypted true, compressed true

== authPlugins=Srp: the client offers only the SHA-1 proof ==
attach refused : Error occurred during login, please check server firebird.log for details [SQLState:08006, ISC error code:335545106]

== wireCrypt=DISABLED: the client refuses to encrypt ==
attach refused : Incompatible wire encryption levels requested on client and server [SQLState:28000, ISC error code:335545064]

detached. bye
```

### C# sample — [`samples/csharp/Samples/Protocol.cs`](samples/csharp/Samples/Protocol.cs)

The same negotiated-session report through [FirebirdClient](https://github.com/FirebirdSQL/NETProvider), the FirebirdSQL ADO.NET provider (`cd samples/csharp && dotnet run -- Protocol`). On the [driver-strategy](client-apis-and-drivers.md#two-ways-to-build-a-driver) axis its default `ServerType` stands with firebirdsql and pure Jaybird. Everything in this document is C# code there: `op_connect`, `op_cond_accept`, Srp256/Srp/Legacy_Auth, `op_crypt` and zlib compression. The engine records the oldest session of all the wire twins, **`P16`** with **`Arc4`**. Version 10.3.4's newest protocol class is `Version16`, and `Arc4` is the only cipher it implements, so it cannot follow Jaybird to `ChaCha` or `libfbclient`/firebirdsql to `ChaCha64`. `MON$CLIENT_VERSION` holds just the provider's assembly version, `10.3.4.0`. Connection-string keys steer the handshake. `Compression=true` adds zlib on top of the cipher, and the engine records `MON$WIRE_COMPRESSED = True`. `WireCrypt=Required` gives the same session as the default, and `WireCrypt=Disabled` is refused because the server requires encryption. Unlike Jaybird's `authPlugins` and the Go driver's cipher choice, the provider has no key for choosing the auth plugin or the cipher. The client side of the session is available through `FbDatabaseInfo`: `GetServerVersion()` (the first `isc_info_firebird_version` line only), `GetProtocolVersion()` and `GetWireCrypt()`.

Verified output (the compressed and `Required` sessions trimmed):

```text
== defaults: WireCrypt=Enabled, the provider's preferences ==
attached to localhost:employee  (WireCrypt=Enabled, Compression=False)
engine version : 6.0.0
protocol       : TCPv4
wire crypt     : Arc4
authenticated  : SYSDBA
MON$ATTACHMENTS, as the server recorded the handshake:
   auth method    : Srp256
   wire protocol  : P16
   wire crypt     : Arc4
   compressed     : False
   client version : 10.3.4.0
the client side (FbDatabaseInfo):
   server version : LI-T6.0.0.2182 Firebird 6.0 3e1aacb
   -> protocol 16, wire crypt Arc4

== Compression=true: zlib on top of the cipher ==
...
   compressed     : True
...
== WireCrypt=Disabled: the client refuses to encrypt ==
attach refused : Incompatible wire encryption levels requested on client and server [SQLSTATE 28000, gds 335545064]

detached. bye
```

### Things to try

- In `srp-handshake.js`, offer only `Srp` instead of `Srp256,Srp` in `CNCT_plugin_list` — the server accepts and the proof drops to SHA-1: the downgrade the in-tree README [warns about](#what-srp256-improves), performed by hand.
- Change the scramble computation to the RFC 5054 form (`PAD(A) | PAD(B)`): authentication keeps working *except* when `A` or `B` happens to have a leading zero byte — run it in a loop and watch [deviation 1](#how-firebirds-srp-differs-from-the-papers) surface as a sporadic failure, the exact bug class independent drivers hit.
- Announce `CNCT_client_crypt = DISABLED` and watch the default-configured server reply with `isc_wirecrypt_incompatible` instead of accepting.
- Run `query.js` with `FB_HOST`/`FB_PORT` pointed at a Firebird 3 or 4 server (if you have one) and see the negotiated protocol drop from 20 to 13/16 with no client change — the version-list negotiation doing its job.

### Debugging this in C++ (gdb)

Before gdb, `strace` shows the protocol at the syscall boundary. Real (trimmed) trace of `protocol_client`:

```text
$ strace -f -e trace=network ./build/protocol_client
socket(AF_INET, SOCK_STREAM|SOCK_CLOEXEC, IPPROTO_TCP) = 3
setsockopt(3, SOL_TCP, TCP_NODELAY, [1], 4) = 0
connect(3, {sa_family=AF_INET, sin_port=htons(3050), sin_addr=inet_addr("127.0.0.1")}, 16) = 0
sendto(3, "\0\0\0\1\0\0\0\0\0\0\0\3\0\0\0$\0\0\0\10employee\0\0\0\v\0\0\1P\t\6SY"..., 592, 0, NULL, 0) = 592
recvfrom(3, "\0\0\0b\377\377\200\24\0\0\0\1\0\0\0\5\0\0\1D@\0F208B299C665C265DD"..., 8192, ...) = 364
sendto(3, "\0\0\0\\\0\0\0@F2FC13832051A0AE588A67F4CC9F4092"..., 116, 0, NULL, 0) = 116
sendto(3, "\0\0\0`\0\0\0\10ChaCha64\0\0\0\tSymmetric\0\0\0", 32, 0, NULL, 0) = 32
recvfrom(3, "\313Q\217&\205\27\300!\272)\354\254C\212\vq\")Pt\322\2\7\221\322lhG\370\202\3625", 8192, ...) = 32
```

The first `sendto` begins `\0\0\0\1` — `op_connect`, opcode 1 in XDR big-endian — and carries `employee` and the login in clear; the first `recvfrom` begins `\0\0\0b` (98, `op_cond_accept`) followed by `\377\377\200\24` = protocol version `0x8014` = 20, with the SRP salt readable as hex text; the `ChaCha64`/`Symmetric` packet is `op_crypt` (the last cleartext packet), and everything after it is ciphertext.

With a [debug build](debugging-firebird.md) you can then debug the *client* half of REMOTE — these functions live in `libfbclient`, so gdb the sample itself with `LD_LIBRARY_PATH` pointing at the debug build's `lib/` (several are `static`, so break by file:line):

```gdb
break INET_connect             # src/remote/inet.cpp:864 — transport connect, before any packet
break interface.cpp:7874       # analyze() — the protocol/plugin negotiation driver
break interface.cpp:7814       # authenticateStep0() — builds the CNCT block: login, plugin list, first SRP step
break SrpClient.cpp:76         # SrpClient::authenticate — each SRP phase; :152 computes the client proof M
break interface.cpp:9781       # send_packet() — every outgoing packet
break protocol.cpp:254         # xdr_protocol() — the XDR (de)serialization of each packet
```

`send_packet` is the choke point: every operation in the [opcode table](#packet-model-opcodes-and-xdr) passes through it, and `p packet->p_operation` names the opcode about to leave the process — set it and step through a whole `protocol_client` session watching `op_connect`, `op_cont_auth`, `op_crypt`, `op_attach`, `op_transaction`, then `op_allocate_statement` / `op_prepare_statement` / `op_execute` / `op_fetch` for each `MON$` query (the attachment-level `openCursor` is prepare-then-execute in `interface.cpp:3978`), and finally `op_detach` — exactly the lifecycle order of the sequence diagram above. At `SrpClient.cpp:152` the backtrace runs from `IProvider::attachDatabase` down through `analyze()` into the plugin, and `sessionKey` holds the 20 SHA-1 bytes that `op_crypt` will turn into the cipher key. See the [debugging guide](debugging-firebird.md) for the debug-build recipe.

## Further research: papers, RFCs and videos

**SRP and the cryptography**

- Thomas Wu, "[The Secure Remote Password Protocol](http://srp.stanford.edu/ndss.html)", Proceedings of the 1998 Internet Society Network and Distributed System Security Symposium (NDSS '98) — the original SRP paper; see also the [SRP project page](http://srp.stanford.edu/).
- [RFC 2945 — The SRP Authentication and Key Exchange System](https://www.rfc-editor.org/rfc/rfc2945) — SRP-3, the definition Firebird's proof structure follows (with the deviations noted above).
- [RFC 5054 — Using SRP for TLS Authentication](https://www.rfc-editor.org/rfc/rfc5054) — SRP-6a and the standard parameter groups; the source of the `PAD()` rules Firebird does *not* use for `u`.
- [Secure Remote Password protocol](https://en.wikipedia.org/wiki/Secure_Remote_Password_protocol) (Wikipedia) — a concise SRP-6a summary with the same variable names used here.
- [NIST SP 800-131A Rev. 1](https://doi.org/10.6028/NIST.SP.800-131Ar1) — the transition guidance on SHA-1 that motivated `Srp256`.

**Firebird protocol and authentication sources**

- [`doc/README.SecureRemotePassword.html`](https://github.com/FirebirdSQL/firebird/blob/master/doc/README.SecureRemotePassword.html) — Firebird's own rationale for the SHA-256 client proof; the primary source for [What Srp256 improves](#what-srp256-improves).
- [`src/remote/protocol.h`](https://github.com/FirebirdSQL/firebird/blob/master/src/remote/protocol.h) — the authoritative opcode and protocol-version list.
- [`src/auth/SecureRemotePassword/srp.cpp`](https://github.com/FirebirdSQL/firebird/blob/master/src/auth/SecureRemotePassword/srp.cpp) and [`srp.h`](https://github.com/FirebirdSQL/firebird/blob/master/src/auth/SecureRemotePassword/srp.h) — the SRP math and the "order of battle" comment.
- [`src/plugins/crypt/`](https://github.com/FirebirdSQL/firebird/tree/master/src/plugins/crypt) — the `Arc4` and `ChaCha` wire-crypt plugins.
- [`doc/README.wire.compression.html`](https://github.com/FirebirdSQL/firebird/blob/master/doc/README.wire.compression.html) — the optional zlib compression negotiated in `op_connect`.

**Videos**

- Dmitry Yemanov, "[Firebird on the road from v4 to v5](https://www.youtube.com/watch?v=4NDGpwCTlEs)" (Firebird Conference 2019) — features that added protocol operations (batch API, scrollable cursors), by the lead developer.
- The database-internals talks collected in the [companion architecture comparison](architecture-comparison.md#videos-and-courses) give the wider context for where authentication and the client/server split sit in a DBMS.
