//! The secrets an environment's modules declare as minted, one of each per environment.
//!
//! A module declares the secrets it reads (`Provides::secrets`); some of them are
//! `minted`, which means the launcher may generate the value once and keep it. Two do
//! today: mangrove's server (`unity-catalog-rs`) encrypts the credentials it stores
//! with a key from `UC_SERVER_KEK`, and MLflow encrypts its AI Gateway's provider keys
//! with `MLFLOW_CRYPTO_KEK_PASSPHRASE`. Both refuse to start without theirs. In a
//! container, trestle passes such a variable through from Compose's process environment
//! by name and never renders it.
//!
//! So on the first Start of a revision whose plan declares one, the app mints it: 32
//! bytes from the OS CSPRNG, base64, in the keychain under the key `trestle var set
//! --secret` uses (`<environment id>/<VAR>`). The environment's local vars on this
//! machine (`trestle var set --local`) hold only a reference, so `trestle up` from the
//! CLI uses the same value. Local, not environment vars: on a team's shared store the
//! environment's vars reach every colleague's machine, whose keychain lacks this key.
//! An environment that already holds the reference in its environment vars (minted
//! before 0.0.14 of the store) keeps it there. There is no fallback: when the keychain
//! fails, Start fails (hydrofoil ADR 0016).
//!
//! A module hosted elsewhere (a Neon Function) declares nothing here: its key is on its
//! deployment.
//!
//! # Keyrings
//!
//! A module may instead seal through the secret server's key service, under a key it
//! names (`Provides::keys`): mangrove's server in a container does, under
//! `unity-catalog-rs/server-kek`, and never sees a key-encryption key. The secret server
//! reads the key's keyring (versions, the active one, aliases) from a variable only its
//! launch environment has, `TRESTLE_KEYRING_<MODULE>__<KEY>`. Before Start, each key
//! the revision seals under gets a keyring, as `trestle up` gives it one
//! ([`ensure_keyrings`]):
//!
//! - imported, once, from the variable the module sealed under before
//!   (`Provides::key_imports`; for Unity Catalog `UC_SERVER_KEK`, the key minted above,
//!   as `kek-1`), so what it sealed still opens. That variable is kept: it is version
//!   1's only other copy;
//! - generated, when there is nothing to import and no earlier instance of the
//!   environment ran a revision that seals under the key, so nothing can be sealed yet;
//! - otherwise, Start fails: a new keyring would leave what was sealed unreadable.
//!
//! The keyring goes to the keychain, and the environment's vars hold the reference,
//! where `trestle key` reads it (`trestle key rotate <ws>/<env> unity-catalog-rs/server-kek`
//! adds versions). On a team's store no keyring is written and such a revision doesn't
//! start, as with `trestle up` (trestle#471): the environment's vars reach every
//! colleague's machine, whose keychain would hold a different keyring for the same data.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use olai_stack_runtime::{Keyring, SecretProviders, SecretValue, kek_id};
use olai_stack_state::{EnvironmentId, SecretRef, Store, VarScope, VarValue};
use olai_stack_topology::{DeclaredSecret, KeyImport, ModuleId, Plan};

use crate::instances::RunError;
use crate::neon::SecretSink;

/// The variable Unity Catalog reads its key-encryption key from.
pub const UC_KEK_VAR: &str = "UC_SERVER_KEK";

/// The variable MLflow derives the key that seals its AI Gateway secrets from.
pub const MLFLOW_PASSPHRASE_VAR: &str = "MLFLOW_CRYPTO_KEK_PASSPHRASE";

/// The passphrase trestle's `mlflow` module hard-coded before it declared
/// [`MLFLOW_PASSPHRASE_VAR`] (olai-stack-topology 0.0.21 and older). An environment
/// whose MLflow ran under it gets it as its minted value, so the keys MLflow stored keep
/// decrypting; `docs/desktop.md` ("Minted secrets") says how to rotate it.
pub const LEGACY_MLFLOW_PASSPHRASE: &str = "lakehouse-dev-kek";

/// The secrets `plan` declares as minted, by name.
pub fn minted(plan: &Plan) -> Vec<DeclaredSecret> {
    plan.declared_secrets()
        .into_iter()
        .filter(|s| s.minted)
        .collect()
}

/// The keychain key `env`'s `var` is stored under, as the CLI names it.
pub fn secret_key(env: &EnvironmentId, var: &str) -> String {
    crate::vars::keychain_key(&env.0, var)
}

/// What to mint a secret as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seed {
    /// 32 random bytes, base64.
    Random,
    /// A value fixed by an older release, which data already depends on.
    Legacy(&'static str),
}

/// Give `env` each of `secrets` it has no variable for (set by hand, in the environment,
/// the workspace or this machine's local vars, or by an earlier Start): mint the value
/// `seed` picks into `sink` and set the local variable to a reference to it. Returns the
/// names it minted.
pub fn ensure_minted(
    store: &Store,
    env: &EnvironmentId,
    sink: &dyn SecretSink,
    secrets: &[DeclaredSecret],
    seed: impl Fn(&str) -> Seed,
) -> Result<Vec<String>, RunError> {
    let environment = store.environment(env)?;
    let workspace = store.workspace_by_id(&environment.workspace)?;
    let local = store.local_vars(env)?;
    let mut minted = Vec::new();
    for secret in secrets {
        let name = secret.name.as_str();
        if [&environment.vars, &workspace.vars, &local]
            .iter()
            .any(|vars| vars.get(name).is_some())
        {
            continue;
        }
        let value = match seed(name) {
            Seed::Random => random_value(name)?,
            Seed::Legacy(value) => value.to_owned(),
        };
        let key = secret_key(env, name);
        sink.set(&key, &value).map_err(|message| RunError::Other {
            message: format!("the keychain refused {name}: {message}"),
        })?;
        let reference = VarValue::Secret(SecretRef {
            provider: sink.provider().to_owned(),
            key,
        });
        store.modify_vars(&VarScope::Local(env.clone()), |vars| {
            // Another writer set it in the meantime: keep theirs.
            if vars.get(name).is_none() {
                vars.set(name, reference);
            }
            Ok::<_, RunError>(())
        })?;
        minted.push(name.to_owned());
    }
    Ok(minted)
}

fn random_value(name: &str) -> Result<String, RunError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| RunError::Other {
        message: format!("no randomness for {name}: {e}"),
    })?;
    Ok(STANDARD.encode(bytes))
}

/// A key a revision's modules seal under through the secret server
/// ([Keyrings](self#keyrings)).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SealingKey {
    /// `<module>/<key>`, as `trestle key` names it.
    pub name: String,
    /// The variable holding its keyring.
    pub var: String,
    /// Where its first version comes from, when its module says.
    pub import: Option<KeyImport>,
}

/// The keys `plan` seals under.
pub fn sealing_keys(plan: &Plan) -> Vec<SealingKey> {
    plan.egress
        .iter()
        .flat_map(|e| e.keys())
        .map(|(module, key): (&ModuleId, _)| SealingKey {
            name: format!("{module}/{}", key.name),
            var: key.env.clone(),
            import: key.import.clone(),
        })
        .collect()
}

/// Give `env` a keyring for each of `keys` it has none for ([Keyrings](self#keyrings)):
/// imported from the key's old variable when that resolves (through `providers`, or this
/// process's environment), else generated when `sealed_before` says no earlier instance
/// sealed under it. The keyring goes into `sink` and the environment's vars hold a
/// reference to it. Returns what it did, a line per key, for the log.
///
/// Refuses on a team's store (`shared`), whose environment vars would share the
/// reference with machines that lack the keyring.
pub fn ensure_keyrings(
    store: &Store,
    env: &EnvironmentId,
    sink: &dyn SecretSink,
    providers: &SecretProviders,
    keys: &[SealingKey],
    shared: bool,
    sealed_before: impl Fn(&SealingKey) -> bool,
) -> Result<Vec<String>, RunError> {
    let environment = store.environment(env)?;
    let workspace = store.workspace_by_id(&environment.workspace)?;
    let local = store.local_vars(env)?;
    let missing: Vec<&SealingKey> = keys
        .iter()
        .filter(|k| {
            ![&environment.vars, &workspace.vars, &local]
                .iter()
                .any(|vars| vars.get(&k.var).is_some())
        })
        .collect();
    if missing.is_empty() {
        return Ok(Vec::new());
    }
    if shared {
        let names: Vec<&str> = missing.iter().map(|k| k.name.as_str()).collect();
        return Err(RunError::Other {
            message: format!(
                "{} seals under {}, whose keyring a team's store can't hold yet: keyrings \
                 live in one machine's keychain, so each machine would hold a different one \
                 for the same sealed data. Run it on this machine's own store \
                 (https://github.com/open-lakehouse/trestle/issues/471).",
                environment.name,
                names.join(", ")
            ),
        });
    }
    let mut done = Vec::new();
    for key in missing {
        let imported = match &key.import {
            Some(import) => lookup(
                [&environment.vars, &workspace.vars, &local],
                providers,
                &import.from,
            )?
            .map(|value| (import, value)),
            None => None,
        };
        let (ring, line) = match imported {
            Some((import, value)) => {
                let ring =
                    Keyring::import(value.expose(), import.alias.as_deref()).map_err(|e| {
                        RunError::Other {
                            message: format!("importing {} for {}: {e}", import.from, key.name),
                        }
                    })?;
                let alias = import
                    .alias
                    .as_deref()
                    .map(|a| format!(" (alias {a})"))
                    .unwrap_or_default();
                let line = format!(
                    "imported {} as {}{alias} for {}, once: from now on its keyring is used",
                    import.from,
                    kek_id(key_of(&key.name), 1),
                    key.name
                );
                (ring, line)
            }
            None if !sealed_before(key) => {
                let ring = Keyring::generate().map_err(|e| RunError::Other {
                    message: format!("a keyring for {}: {e}", key.name),
                })?;
                (ring, format!("made a keyring for {}", key.name))
            }
            None => {
                let from = key
                    .import
                    .as_ref()
                    .map(|i| format!(", and {}, which it sealed under before, is not set", i.from))
                    .unwrap_or_default();
                return Err(RunError::Other {
                    message: format!(
                        "{} has no keyring on {}{from}: starting on a new one would leave what \
                         it sealed unreadable. Set the old key again, or, if nothing was \
                         sealed, `trestle key rotate <workspace>/{} {}` makes one.",
                        key.name, environment.name, environment.name, key.name
                    ),
                });
            }
        };
        write(store, env, sink, providers, &key.var, &ring)?;
        done.push(line);
    }
    Ok(done)
}

/// `<key>` of `<module>/<key>`.
fn key_of(name: &str) -> &str {
    name.rsplit_once('/').map_or(name, |(_, key)| key)
}

/// `var`'s value in the first of `layers` that sets it, else in this process's environment.
fn lookup(
    layers: [&olai_stack_state::VarSet; 3],
    providers: &SecretProviders,
    var: &str,
) -> Result<Option<SecretValue>, RunError> {
    match layers.iter().find_map(|vars| vars.get(var)) {
        Some(VarValue::Secret(r)) => providers.resolve(r).map(Some).map_err(|e| RunError::Other {
            message: format!("reading {var}: {e}"),
        }),
        Some(VarValue::Literal(v)) => Ok(Some(SecretValue::new(v.clone()))),
        None => Ok(std::env::var(var)
            .ok()
            .filter(|v| !v.is_empty())
            .map(SecretValue::new)),
    }
}

/// Keep `ring` in `sink` under `env`'s key for `var`, reference it from the environment's
/// vars, and read it back: what was written must be what is stored.
fn write(
    store: &Store,
    env: &EnvironmentId,
    sink: &dyn SecretSink,
    providers: &SecretProviders,
    var: &str,
    ring: &Keyring,
) -> Result<(), RunError> {
    let key = secret_key(env, var);
    sink.set(&key, ring.to_secret().expose())
        .map_err(|message| RunError::Other {
            message: format!("the keychain refused {var}: {message}"),
        })?;
    let reference = SecretRef {
        provider: sink.provider().to_owned(),
        key,
    };
    store.modify_vars(&VarScope::Environment(env.clone()), |vars| {
        if vars.get(var).is_none() {
            vars.set(var, VarValue::Secret(reference.clone()));
        }
        Ok::<_, RunError>(())
    })?;
    let stored = match store.environment(env)?.vars.get(var) {
        Some(VarValue::Secret(r)) => providers.resolve(r).ok(),
        _ => None,
    };
    match stored.map(|v| Keyring::from_json(v.expose())) {
        Some(Ok(back)) if &back == ring => Ok(()),
        _ => Err(RunError::Other {
            message: format!(
                "the keyring {var} read back differs from what was written; check the \
                 keychain entry before starting again"
            ),
        }),
    }
}
