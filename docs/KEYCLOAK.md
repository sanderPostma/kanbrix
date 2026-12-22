# Keycloak Integration Guide

Kanbrix supports Keycloak out of the box via standard OpenID Connect (Authorization Code + PKCE `S256`), while keeping the existing email/password registration and login flow enabled by default.

## 1. Quick Start (Local Development with Docker)

Run Kanbrix alongside a pre-configured Keycloak instance:

```bash
docker compose -f docker-compose.yml -f docker-compose.keycloak.yml up --build
```

This starts:
- **Kanbrix Web**: `http://localhost:5173`
- **Keycloak Admin Console**: `http://localhost:8180` (`admin` / `admin`)
- **Pre-imported Realm**: `kanbrix` (from `deploy/keycloak/kanbrix-realm.json`)
- **Demo Keycloak User**: `demo@kanbrix.local` / `password123` (`emailVerified: true`, realm role `kanbrix-admin`)

On `/login` and `/register`, both the existing email/password forms and the **"Continue with Keycloak"** button are available.

## 2. Production Setup

1. Deploy Keycloak behind HTTPS (e.g. `https://auth.yourdomain.com`) with `KC_HOSTNAME=https://auth.yourdomain.com`, `KC_PROXY_HEADERS=xforwarded`, and `KC_HTTP_ENABLED=true`.
2. Import `deploy/keycloak/kanbrix-realm.json` (or create the `kanbrix` realm & confidential `kanbrix` client manually), then:
   - **Rotate the client secret** on the `kanbrix` client (do not keep `kanbrix-dev-secret`).
   - Delete or disable the `demo@kanbrix.local` user.
   - Update **Valid redirect URIs** to `https://kanbrix.yourdomain.com/api/v1/auth/oidc/callback`.
   - Update **Web origins** to `https://kanbrix.yourdomain.com`.
   - Update **Valid post logout redirect URIs** to `https://kanbrix.yourdomain.com/*`.
   - Ensure users have **Email verified = ON** (or enable *Realm settings → Login → Verify email*).
3. Configure Kanbrix `.env`:

```env
OIDC_PROVIDER_NAME=Keycloak
OIDC_ISSUER=https://auth.yourdomain.com/realms/kanbrix
OIDC_CLIENT_ID=kanbrix
OIDC_CLIENT_SECRET=<your-rotated-client-secret>
OIDC_REDIRECT_URI=https://kanbrix.yourdomain.com/api/v1/auth/oidc/callback
OIDC_SCOPES=openid profile email
OIDC_SINGLE_LOGOUT=true
AUTH_ALLOW_LOCAL_LOGIN=true
```

> If `kanbrix-api` reaches Keycloak over an internal Docker network URL different from `OIDC_ISSUER`, set `OIDC_INTERNAL_URL=http://keycloak:8080/realms/kanbrix`. Browser redirects still use `OIDC_ISSUER` while server-to-server discovery, token exchange, and JWKS calls use `OIDC_INTERNAL_URL`.

## 3. Optional Features

### Keep or Disable Local Email/Password Login
- By default, `AUTH_ALLOW_LOCAL_LOGIN=true`, so existing email/password login and registration remain active alongside Keycloak.
- To enforce Keycloak-only authentication, set `AUTH_ALLOW_LOCAL_LOGIN=false` (only takes effect when OIDC is configured).
- To keep password login but stop open sign-up, set `AUTH_ALLOW_REGISTRATION=false`. Password registration then requires a workspace invitation link; existing users and SSO sign-in are unaffected. The API does not start when the value is anything but `true` or `false`.

### Single Logout (RP-Initiated Logout)
- Enabled by default (`OIDC_SINGLE_LOGOUT=true`).
- Users who signed in via Keycloak are redirected to Keycloak's `end_session_endpoint` when logging out of Kanbrix, ending both sessions cleanly.
- Users who signed in with local email/password are unaffected and log out locally as usual.

### Workspace Role Sync from Keycloak Roles / Groups
Set `OIDC_ROLE_SYNC_WORKSPACE_SLUG=<workspace-slug>` to automatically sync a user's workspace membership role on every Keycloak login:

| Keycloak role / group | Kanbrix workspace role |
| --- | --- |
| `kanbrix-owner` or `owner` | `Owner` |
| `kanbrix-admin` or `admin` | `Admin` |
| `kanbrix-member` or `member` | `Member` |
| `kanbrix-viewer` or `viewer` | `Viewer` |

Kanbrix inspects `OIDC_ROLE_CLAIM` (if set), `roles`, `realm_access.roles`, `resource_access.<client_id>.roles`, and `groups`, choosing the highest-privilege match. The workspace's `owner_id` is never demoted.

## 4. MCP Server OAuth via Keycloak

To authenticate remote MCP clients (`apps/mcp`) against the same Keycloak realm:
1. In Keycloak, open client `kanbrix-mcp` → *Client scopes* → `kanbrix-mcp-dedicated` → `kanbrix-mcp-audience` mapper and set **Included Custom Audience** to your public `KANBRIX_MCP_URL` (e.g. `https://board.yourdomain.com/mcp`).
2. Configure `.env.mcp-oauth`:

```env
KANBRIX_URL=https://board.yourdomain.com
KANBRIX_WORKSPACE=engineering
KANBRIX_MCP_URL=https://board.yourdomain.com/mcp
KANBRIX_OAUTH_ISSUER=https://auth.yourdomain.com/realms/kanbrix
KANBRIX_OAUTH_JWKS_URL=https://auth.yourdomain.com/realms/kanbrix/protocol/openid-connect/certs
KANBRIX_OAUTH_BINDINGS_FILE=/etc/kanbrix-mcp/oauth-bindings.json
```

3. Map each Keycloak user's `sub` UUID to their Kanbrix PAT (`kbx_pat_...`) in `oauth-bindings.json`.

## 5. Enterprise SCIM 2.0 Directory Sync (v1.3.0)

In addition to just-in-time OIDC role sync, Kanbrix v1.3.0 exposes RFC 7644 SCIM 2.0 endpoints (`GET/POST /api/v1/scim/v2/Users`) for automated directory provisioning from Keycloak SCIM plugins, Okta, or Microsoft Entra ID:

1. As a workspace **Owner** or **Admin**, open **Settings → Members → Enterprise SCIM 2.0 Provisioning** and create a SCIM Bearer token (`kbx_scim_...`).
2. Configure your identity provider's SCIM 2.0 connector with:
   - **Base URL:** `https://kanbrix.yourdomain.com/api/v1/scim/v2`
   - **Authentication:** Bearer Token (`kbx_scim_...`)
3. Provisioned users are automatically created (or matched by email) and added to the scoped Kanbrix workspace.
