# portald

The customer portal for an eMSP's drivers, private payers and fleet billing delegates, in German and English.

Customers sign in to see their charging agreements and meter receipts. Each agreement links to its archived price and shows the status of a recorded withdrawal. Bills and the balance are the account system’s: the overview links to its portal (`[account_system].portal_url`). A driver grant opens only that driver’s agreements and receipts, including a charge at a partner’s point with its signed values for transparency software. A grant comes from an invitation code the desk makes and the signed-in customer redeems once, on the overview. The overview also shows the customer ID that support finds the person by.

Set `[portal].public_url` to the customer-facing origin. Use HTTPS on a dedicated hostname for deployment. For a local estate use `http://127.0.0.1:9589`. The listener uses `PORTALD_HTTP_BIND` and defaults to `127.0.0.1:9589`. The portal presents the customer's access token to `[services].empd` for the grants and to `[services].billd` for the charging history. Charging receipts and archived prices use the configured `[receipts].public_url`.

Customers sign in at the operator's OpenID Connect provider, named in `[portal.sign_in]`: `issuer`, `client_id`, `client_secret_env`, `audience` (an absolute URI, never the client id), and optionally `scopes`, `idle_minutes` (30) and `absolute_hours` (8). The portal is a confidential client: authorization code with PKCE `S256`, `state`, `nonce` and `resource`. Register `<public_url>/customer/callback` as the redirect address and `<public_url>/customer/backchannel-logout` for Back-Channel Logout. The provider must issue JWT access tokens (`typ` `at+jwt`) for the audience, put `sid` in the ID token and publish `code_challenge_methods_supported` with `S256`.

The browser holds one cookie, the session id: `__Host-emob_customer`, `Path=/`, `Secure`, `HttpOnly`, `SameSite=Lax`, no `Domain`. Tokens stay in the portal's memory; a restart signs everyone out. A session ends after its idle and its absolute time, at sign-out, when the provider refuses a refresh, and when the provider sends a logout token. A person holds at most five sessions: a sixth sign-in ends their idlest. While the provider does not answer, the portal says so and offers no other way in. Staff credentials and driver cards cannot sign in.

`portald`'s feature `local-idp` builds an identity provider for the demo and the tests (`cargo xtask idp --listen 127.0.0.1:<port>`). It binds loopback only and is not part of a released build.

Every page links the operator's imprint and privacy notice (`[portal].imprint_url`, `privacy_url`) and `/accessibility`, which describes the service, how it meets WCAG 2.2 AA and names the market-surveillance authority. `/readyz` names a link that is not set.

The provider daemon checks the access token on every request and owns the grants. Billing checks the current grants on every history request. If billing is unavailable, the customer can still inspect agreements. If the provider is unavailable, local pages show a retry action and withhold customer data.

Run `cargo test -p portald` for the browser boundary checks and `just e2e` for the standalone owner workflow.
