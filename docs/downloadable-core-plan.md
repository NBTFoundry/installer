# Downloadable installer actions for the phone app

Implementation and checks: [branch validation](downloadable-core-validation.md).

## Goal and agreed design

Keep the compiled Rust core for SSH, network discovery, activation, streaming,
cryptography, release verification, and reusable coding mechanics. Download the
JavaScript that defines installer actions, command sequences, coding data, and
result checks. Publish it beside the desktop installers in each installer
release, signed with a dedicated installer-core key.

This gives the phone native transport performance while allowing installer and
coding behavior to change without rebuilding the phone app. Changes to the
native interface or mechanics still require a store build.

Work on `downloadable-installer-core` in task worktrees for `installer`,
`mobile-app`, and `NBTFoundry.github.io`. Keep the feature on that branch through
validation. Add `manager` to the task if its kit packaging needs changes.

## Responsibilities

| Compiled Rust / native module | Downloaded JavaScript |
| --- | --- |
| SSH handshake, authentication, channels, legacy algorithms, connection ownership | Commands, standard input, action order, retry decisions |
| Stream stdin and release files; collect bounded stdout, stderr, exit status, signal and truncation | Interpret output, check expected acknowledgements and read-back values, choose success or failure |
| Gateway discovery, head-unit search, activation relay transport, network binding | Decide when to search again or offer activation; wait for explicit user consent |
| Verify manager releases, unpack the launcher, retain verified file handles | Select release and orchestrate staging, install, update and cleanup |
| Generic bounded coding parsing, token validation and serialization | Coding field definitions, desired values, read/write/backup/restore actions and result checks |
| Core signature verification and file limits | Installer phases, messages and events consumed by the existing screens |
| Android network ownership, route restrictions, file confinement and lifetime limits | Installation and coding workflow state |

Rust returns facts about execution. JavaScript decides what those facts mean
for an installer or coding action. Neither install/update steps nor coding field
names should be baked into the new mobile transport interface.

The first JS release preserves existing behavior, including `REMOTE_HMI`, `A4A`
and `A4A_REMOTE_APPS`, changing only `nicht_aktiv` to the corresponding `aktiv`
value, backing up before writes and reading back after each write. Those field
definitions and transition rules live in JS. Rust retains generic syntax and
size validation, rather than a second copy of this action-specific data.

## Rust interface

Extract reusable operations from `core/src/ssh.rs` without changing the desktop
installer's behavior. Its private `Link`, `Output` and `execute` already separate
SSH execution from most of the workflow; expose a cohesive transport module
that both the existing desktop flow and mobile bindings use.

The interface must cover:

- A session with discovery, connection, activation and disconnect operations.
  Activation requires an explicit approval from the app; it remains a separate
  operation from discovering that SSH is unavailable.
- Execute a command with bounded stdin, timeout and output limits, returning
  stdout, stderr, exit status, signal, truncation and transfer completion.
  A command's nonzero exit is a command result; transport failures are distinct.
- Stream input from verified release components or a confined local file;
  large manager releases do not cross the JS bridge as byte arrays. Emit
  progress for bytes written to the socket, preserving current semantics.
- Preserve the login-shell wrapper and support execution on `hu-omap` when
  SSH lands on `hu-jacinto`. JS interprets target-probe results and selects
  the target; Rust validates the supported execution target.
- Open a manager release only after native verification with the manager key.
  Return an opaque handle, metadata and named verified components. Tie reads
  to the verified content so replacing a path cannot bypass verification.
- Generic coding parsing and serialization with caller-supplied field
  definitions, validated tokens and bounded data. Coding values travel on
  stdin, never through unescaped command interpolation.
- Cancellation, deadlines, resource cleanup and fixed error codes. A disconnect
  invalidates handles and interrupts outstanding work. Serialize actions within
  a session.

Native limits remain effective independently of the downloaded workflow:
network destinations and routes, file paths, input/output sizes and handle
ownership. JS action definitions remain trusted code: executing them requires
the dedicated signature. Passing a `host` object to evaluated JS is an interface,
not an isolation sandbox inside the app's JS runtime.

## JavaScript actions

Add an MPL-2.0 TypeScript package under `installer/js/`, bundled into one source
payload. It uses the versioned native interface and emits the existing mobile
installer events, keeping the screens and state reducer stable.

Keep responsibilities small: session orchestration, install/update, tool actions,
coding definitions/actions, result checks and compatibility. Actions specify
their commands, inputs, expected output and failure recovery. Coding uses the
same pattern, including backup, restore and read-back verification.

Preserve QNX command constraints: login shell, supported utilities, final
acknowledgements, no dependency on `rm` exit status, no user values interpolated
into shell commands. Failure handling must attempt partition remount and staging
cleanup; a disconnected car can prevent remote cleanup and must be reported.
Reboot, removal, activation and coding retain their existing user confirmations.

Desktop keeps its current Rust workflow initially. Both desktop and mobile use
the extracted Rust mechanics. Behavior fixtures and fake-head-unit scenarios
cover the action logic still implemented in both languages.

## Dedicated signing key

Use a new installer-core key pair. Keep the existing manager and apps keys and
their trust purposes unchanged.

- Algorithm: RSA-3072 with SHA-256 / PKCS#1 v1.5, matching existing verification
  primitives. Verify the pair before configuring any release secret.
- Public key: canonical `installer/release/installer-core-public.pem`, copied
  into the mobile native verifier and catalog verifier, with equality checked
  during validation.
- Private key: the approved local keys folder and Bitwarden; CI receives it as
  `INSTALLER_CORE_SIGNING_KEY` in the installer's protected `release` environment.
  Never print it, commit it or use the manager key as a fallback.
- Keep protected signing approvals. A feature branch builds unsigned artifacts
  and runs verification tests with disposable fixture keys; it cannot publish
  production-signed cores.
- Kit builds can embed a core for offline use. A development key must be an
  explicit kit build input; store builds never accept an extra development key.

Key generation and CI provisioning are implementation steps, not completed by
this plan. Introducing this trust root does not rotate what existing cars trust.

## Signed core package and compatibility

Define a core-specific envelope with explicit byte offsets and length limits;
do not reuse a manager-release magic. Use the eight-byte magic `NBTCORE1`, then
big-endian manifest and signature lengths, the manifest, a 384-byte signature,
and the UTF-8 JS payload. Sign the magic, lengths and manifest; the manifest
includes the payload size and SHA-256 so the signature authenticates the code.

The manifest records version, monotonic sequence, platform `phone-js`, and a
native interface compatibility version. The native loader bounds all lengths,
rejects duplicate or unknown required fields, verifies the signature and payload
digest, and rejects unsupported interface versions before evaluation.

Keep the core version aligned with the full installer release. The catalog
lists the newest stable and eligible beta cores per supported native interface
version; retaining only the newest interface would strand older phone builds.
Selection follows the user's beta preference and compatibility with the native
host. Already accepted higher sequences prevent silent rollback; switching off
betas must not silently lower that floor. Retain the compatible cached core and
explain when a newer stable is not yet available.

Download to a temporary file, verify completely, then promote atomically.
Reverify cached bytes before execution. Retain the last working package until
the new one has loaded successfully. Never lower the accepted sequence after a
failed load, and never replace the running core during an active car session.

## Repository changes

| Repository | Changes |
| --- | --- |
| `installer` | Extract Rust mechanics, expose mobile transport/coding interface, add JS actions and tests, package/sign the core, attach it to full installer releases |
| `mobile-app` | Keep Rust, cargo-ndk, UniFFI, JNA, native build hooks and EAS pins; adapt the native module, add verified core download/cache/load, preserve UI events |
| `NBTFoundry.github.io` | Verify core artifacts with the dedicated public key and publish compatible core metadata outside the application list; document downloads in privacy text |
| `manager`, if needed | Keep native phone build prerequisites; adapt offline kit assets to include a signed JS core |

The phone downloads a core when the user enters the installer flow, with clear
download/retry/cache states. An offline phone with an accepted cached core can
continue. A phone without one explains that the download is required. Old app
builds keep their existing bundled native workflow.

## Implementation and verification order

1. Prove signed downloaded source can be evaluated in the actual release Hermes
   build and call the native module, with verification occurring first. Measure
   native file streaming through the proposed interface. Treat runtime loading
   and store-policy suitability as validation tasks, rather than assuming them.
2. Extract Rust execution and coding mechanics, keeping desktop regression
   coverage. Verify timeout, cancellation, early remote exit, output truncation,
   target selection, input validation and streaming progress behavior.
3. Expose the versioned mobile interface and port JS commands, coding data,
   action orchestration and result checks. Test workflows against a fake host
   and a scripted SSH head unit, comparing resulting commands, stdin and events
   with the existing flow. Include failed coding reads/writes and restore.
4. Implement package verification, selection, cache and loader. Cover tampered
   manifest/payload, wrong key, manager package substitution, bad lengths,
   interface mismatch, rollback, interrupted downloads and failed evaluation.
5. Add release signing and catalog support, then integrate the installer screens,
   offline kit path and documentation. Run the affected Rust, JS, catalog and
   Android checks, plus a phone APK build.
6. Validate install, update, coding and restore on the actual phone/car, including
   Wi-Fi ENET and cable routes. Keep host/emulator evidence distinct from car
   evidence and report native throughput compared with the current app.
7. Release a signed compatible core and verify its catalog entry before shipping
   the store build that requires it. Landing and release remain separate from
   the feature-branch work.
