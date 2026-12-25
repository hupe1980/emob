+++
title = "Customer sign-in"
weight = 13
description = "Let EV drivers sign in to emob's customer portal at your own OpenID Connect provider: client settings, token claims, invitations, logout and common errors."

[extra]
state = "built"
nav = "Customer sign-in"
+++

Drivers sign in to emob's customer portal at your own OpenID Connect provider (Keycloak, Entra ID, Auth0 or any other). emob stores no customer password. The provider says who a person is; `empd` says what that person may see, and it starts empty: a sign-in alone shows nothing.

## How do I connect my identity provider?

Register one confidential client:

| Setting | Value |
|---|---|
| Flow | authorization code with PKCE `S256` |
| Redirect address | `<portal public_url>/customer/callback` |
| Back-channel logout address | `<portal public_url>/customer/backchannel-logout`, session required |
| Post-logout redirect address | `<portal public_url>` |
| Access token | a JWT with `typ` `at+jwt` `[RFC 9068 §4]` for the audience below |
| ID token | carries `sid` |

Then name it in the estate file:

```toml
[portal]
public_url = "https://portal.example.com"

[portal.sign_in]
issuer            = "https://id.example.com/realms/customers"
client_id         = "emob-portal"
client_secret_env = "EMOB_PORTAL_CLIENT_SECRET"
audience          = "https://emob.example.com/customer"   # an absolute URI, never the client id
```

`idle_minutes` (30) and `absolute_hours` (8) bound a session; `scopes` adds what your provider wants for a refresh token. Check the file with `cargo xtask check --secrets estate.toml`.

`just demo` brings its own identity provider on loopback, so you can walk the whole flow without one.

## How does a customer get access?

1. In Heute, a named writer opens **Portal access** and invites the customer to an **agreement** (its receipts and terms) or a **billing account** (every agreement it pays for). The page shows the code once.
2. The customer signs in to the portal and enters the code within 14 days. It works once.
3. Removing the grant applies to the customer's next request. Support finds the person by the customer ID the portal shows them.

Fleet drivers each redeem an invitation to their own agreement, while the fleet's finance person redeems one to the account.

## Where are the tokens kept?

In `portald`'s memory, and nowhere else. The browser holds one cookie, `__Host-emob_customer`: `Secure`, `HttpOnly`, `SameSite=Lax`. A restart signs everyone out. A person holds at most five sessions.

`empd` and `billd` check the access token's signature, issuer, audience and expiry themselves on every request, so the portal cannot claim to act for somebody it does not.

## When does a session end?

- after the idle or the absolute time;
- when the customer signs out, which also ends the session at the provider;
- when the provider sends a logout token `[OIDC BCL 1.0 §2.8]`: the session is gone before the provider gets its answer;
- when the provider refuses to refresh it, for instance because the account was disabled.

## What if it does not work?

| You see | Check |
|---|---|
| "The sign-in service does not answer" | `issuer` is reachable from `portald`, its discovery document names exactly that issuer, every endpoint is `https`, and `code_challenge_methods_supported` contains `S256` |
| The sign-in fails after the provider's page | the redirect address, the client secret, and that the ID token carries `sid` |
| Signed in, and every page asks to sign in again | the access token is a JWT with `typ` `at+jwt` and the configured `audience` |
| Signed in and nothing to see | the customer has not redeemed an invitation yet |

**Related:** [Customer portal](@/docs/run-the-estate.md#customer-portal) · [Erase customer portal access](@/docs/run-the-estate.md#erase-customer-portal-access) · [Settlement and billing](@/docs/settlement.md)
