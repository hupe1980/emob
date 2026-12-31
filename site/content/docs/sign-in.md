+++
title = "Sign-in"
weight = 13
description = "Staff, customers and software agents sign in at your own OpenID Connect provider: client settings, roles, audiences, invitations, logout and common errors."

[extra]
nav = "Sign-in"
+++

Everybody signs in at your own OpenID Connect provider (Keycloak, Entra ID, Auth0 or any other). emob stores no password and hands out no token.

| Who | Signs in to | Gets | May do |
|---|---|---|---|
| staff | the desk (`deskd`), or an assistant at its `/mcp` | an access token for the staff audience | what the roles in the token allow |
| customers | the portal (`portald`) | an access token for the customer audience | nothing until they redeem an invitation |
| software agents | `csmsd`'s [gate](@/docs/agents.md) | a short-lived token by client credentials, for the agent audience | what their manifest grants |

The three audiences must differ where the issuer is the same; `cargo xtask check` refuses an estate where they do not. Every daemon checks signature, issuer, audience and expiry itself, on every request and against real time.

## How do staff sign in?

Register one confidential client for the desk:

| Setting | Value |
|---|---|
| Flow | authorization code with PKCE `S256` |
| Redirect address | `<desk public_url>/callback` |
| Back-channel logout address | `<desk public_url>/backchannel-logout`, session required |
| Post-logout redirect address | `<desk public_url>/signed-out` |
| Access token | a JWT with `typ` `at+jwt` `[RFC 9068 §4]` for the staff audience, listing the person's roles |
| ID token | carries `sid` |

```toml
[desk]
public_url = "https://desk.example.com"

[staff]
roles_claim    = "realm_access.roles"               # "roles" by default
agent_audience = "https://emob.example.com/agents"  # only with [[agents]]

[staff.sign_in]
issuer            = "https://id.example.com/realms/staff"
client_id         = "emob-desk"
client_secret_env = "EMOB_DESK_CLIENT_SECRET"
audience          = "https://emob.example.com/staff"
scopes            = ["openid", "profile"]           # `profile` shows people's names

[staff.roles]              # your provider's name of each role
read    = "emob-read"
write   = "emob-write"     # stations, cards, contracts, partners
finance = "emob-finance"   # month amounts, handovers; with write, credits
privacy = "emob-privacy"   # customer erasure
```

Any role lets a person read. Somebody without one is refused: there is no default role. A role you take away counts from the person's next token.

Journals name a person by a digest of the issuer and `sub`, never by name. To find what somebody did, print theirs with `emob subject <issuer> <sub>` and search for `operator:<that>`.

## How does an agent get its token?

Register a client per agent with the client-credentials grant and the agent audience, and name its `client_id` in [`[[agents]]`](@/docs/agents.md#how-do-i-set-them-up). The agent asks your provider for a token and presents it as a bearer. An expired one is refused. For the agents `agentd` runs, name the variable with the client's secret as `client_secret_env`. An agent that acts also [signs each call](@/docs/agents.md#how-does-an-agent-sign-a-call).

## How do I connect the customers' provider?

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

`just demo` brings its own identity provider on loopback, for staff and customers, so you can walk the whole flow without one.

## How does a customer get access?

1. In Heute, a named writer opens **Portal access** and invites the customer to an **agreement** (its receipts and terms) or a **billing account** (every agreement it pays for). The page shows the code once.
2. The customer signs in to the portal and enters the code within 14 days. It works once.
3. Removing the grant applies to the customer's next request. Support finds the person by the customer ID the portal shows them.

Fleet drivers each redeem an invitation to their own agreement, while the fleet's finance person redeems one to the account.

## Where are the tokens kept?

In the memory of `portald` (customers) and `deskd` (staff), and nowhere else. The browser holds one `__Host-` cookie: `Secure`, `HttpOnly`, `SameSite=Lax`. A restart signs everyone out. A person holds at most five sessions.

The daemons behind them check the access token themselves, so neither page can claim to act for somebody it does not.

## When does a session end?

- after the idle or the absolute time;
- when the person signs out, which also ends the session at the provider;
- when the provider sends a logout token `[OIDC BCL 1.0 §2.8]`: the session is gone before the provider gets its answer;
- when the provider refuses to refresh it, for instance because the account was disabled.

## What if it does not work?

| You see | Check |
|---|---|
| "The sign-in service does not answer" | `issuer` is reachable from the daemon, its discovery document names exactly that issuer, every endpoint is `https`, and `code_challenge_methods_supported` contains `S256` |
| The sign-in fails after the provider's page | the redirect address, the client secret, and that the ID token carries `sid` |
| Signed in, and every page asks to sign in again | the access token is a JWT with `typ` `at+jwt` and the configured `audience` |
| "No role" on the desk | `roles_claim` names the claim that lists roles in the **access** token, and `[staff.roles]` your provider's names |
| A customer signed in and sees nothing | the customer has not redeemed an invitation yet |

**Related:** [Customer portal](@/docs/run-the-estate.md#customer-portal) · [Erase customer portal access](@/docs/desk.md#erase-customer-portal-access) · [Settlement and billing](@/docs/settlement.md)
