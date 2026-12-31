# portald

The customer portal of an e-mobility provider: drivers, private payers and fleet delegates see their charging agreements, receipts and what their car earned by feeding back, in German and English.

- **Agreements** with the price they were made at, and the state of a withdrawal.
- **Receipts** of every charge, at your points and at a partner's, with the signed values for transparency software.
- **Bills and balance** are the account system's: the portal links to `[account_system] portal_url`.

A customer sees nothing until they redeem an invitation from the [desk](https://hupe1980.github.io/emob/docs/desk/). A driver's invitation opens that driver's agreements only. `portald` keeps no data: it asks `empd` for the agreements and `billd` for the history with the customer's own token, and both check it on each request. When `billd` does not answer, agreements are still shown; when `empd` does not, no customer data is.

## Configuration

| Variable | Default | Purpose |
|---|---|---|
| `EMOB_ESTATE` | `./estate.toml` | the keys below |
| the variable in `[portal.sign_in] client_secret_env` | **required** | the portal's secret at your identity provider |
| `PORTALD_HTTP_BIND` | `127.0.0.1:9589` | HTTP |

| Estate key | Meaning |
|---|---|
| `[portal] public_url` | the address customers open: HTTPS on a hostname of its own, or loopback |
| `[portal] imprint_url`, `privacy_url` | linked from every page `[DDG §5]`; `/readyz` names one that is missing |
| `[portal.sign_in] issuer`, `client_id`, `audience` | your OpenID Connect provider; the audience is an absolute URI, not the client ID |
| `[portal.sign_in] scopes`, `idle_minutes`, `absolute_hours` | optional; a session ends after 30 minutes without use and after 8 hours |

## What the identity provider needs

- Redirect address `<public_url>/customer/callback`, back-channel logout `<public_url>/customer/backchannel-logout`.
- Authorization code with PKCE `S256`, announced in `code_challenge_methods_supported`.
- JWT access tokens (`typ` `at+jwt`) for the audience, and `sid` in the ID token.

Tokens stay in `portald`'s memory and the browser holds one session cookie, so a restart signs everybody out. A person has at most five sessions. Staff accounts and driver cards cannot sign in. See [Sign-in](https://hupe1980.github.io/emob/docs/sign-in/).

`/accessibility` states how the portal meets WCAG 2.2 AA and names the market surveillance authority.

## Run it

```console
just demo    # the whole estate, with a customer to sign in as
just up      # in containers, portald on localhost:8089
```

More: [Customer portal](https://hupe1980.github.io/emob/docs/run-the-estate/).

## License

MIT OR Apache-2.0
