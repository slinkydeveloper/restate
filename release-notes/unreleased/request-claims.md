# Request claims: signed, post-quantum tokens handlers can request

## New Feature

### What Changed

Handlers can ask Restate for a fresh signed token describing the invocation they are running. The
token is a JWT signed with ML-DSA-44, a post-quantum signature scheme. It carries the invocation id,
the service, the handler and, for virtual objects and workflows, the key. A handler can pass it to
another system to prove which Restate invocation is calling, and that system verifies it with your
public key.

Tokens are only issued when you configure a signing key under `worker.invoker.request-claims`. The
key is separate from the request identity key (`request-identity-private-key-pem-file`), which keeps
working as before.

### Why This Matters

Request identity signs every request Restate sends to your services. That proves to the service
that Restate is calling, but the token is tied to that one request. Request claims are issued on
demand, only when a handler asks, so handlers get a fresh token whenever they need one. The
post-quantum signatures, which are bigger and slower to produce, are only paid for when used.

### Impact on Users

- Nothing changes unless you configure the new options.
- Handlers request claims through the SDK. This needs service protocol V8 and an SDK release that
  supports request claims.
- Tokens can't be used as request identity tokens, because they have no `aud` claim.
- Tokens are about 3.4 KB, mostly the ML-DSA-44 signature.

### Migration Guidance

To enable request claims, generate an ML-DSA-44 key with OpenSSL 3.5 or newer and point Restate at it:

```shell
openssl genpkey -algorithm ML-DSA-44 -out claims-key.pem
openssl pkey -in claims-key.pem -pubout -out claims-key.pub.pem
```

```toml
[worker.invoker.request-claims]
private-key-pem-file = "/var/secrets/claims-key.pem"
# Optional: how long tokens are valid, and the tolerated clock skew. Default: 60s.
expiration = "60s"
# Optional: where you publish the public key, set as the `jku` header of every token.
public-key-url = "https://example.com/restate-claims-key"
```

Restate reads the key when a partition processor becomes leader. Restate doesn't serve the public
key: publish it yourself, for example at `public-key-url`, for the systems that verify the tokens.
