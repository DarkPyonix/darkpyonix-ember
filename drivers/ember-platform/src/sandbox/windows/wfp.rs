//! The network block of the elevated Windows sandbox (SPEC `FR-X9l`): persistent WFP filters
//! that block every connect, accept and bind of the offline sandbox accounts, loopback included.
//! Adapted from codex-rs `windows-sandbox-rs` `wfp.rs` at rust-v0.167.0 (Apache-2.0,
//! <https://github.com/openai/codex>): the engine session, transaction, provider, sublayer and
//! the `ALE_USER_ID` condition (`UserMatchCondition`). Codex adds Windows Firewall rules scoped
//! to the same SID (`setup_provisioning/firewall.rs`); those rules are WFP filters at the same
//! ALE layers, so Ember installs filters only, at the connect, accept and resource-assignment
//! layers with the user condition alone.

use std::io;
use std::ptr::{null, null_mut};

use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{
    LocalFree, FWP_E_ALREADY_EXISTS, FWP_E_FILTER_NOT_FOUND, FWP_E_NOT_FOUND, HANDLE, HLOCAL,
};
use windows_sys::Win32::NetworkManagement::WindowsFilteringPlatform::{
    FwpmEngineClose0, FwpmEngineOpen0, FwpmFilterAdd0, FwpmFilterDeleteByKey0, FwpmProviderAdd0,
    FwpmSubLayerAdd0, FwpmTransactionAbort0, FwpmTransactionBegin0, FwpmTransactionCommit0,
    FWPM_ACTION0, FWPM_CONDITION_ALE_USER_ID, FWPM_DISPLAY_DATA0, FWPM_FILTER0,
    FWPM_FILTER_CONDITION0, FWPM_FILTER_FLAG_PERSISTENT, FWPM_LAYER_ALE_AUTH_CONNECT_V4,
    FWPM_LAYER_ALE_AUTH_CONNECT_V6, FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V4,
    FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V6, FWPM_LAYER_ALE_RESOURCE_ASSIGNMENT_V4,
    FWPM_LAYER_ALE_RESOURCE_ASSIGNMENT_V6, FWPM_PROVIDER0, FWPM_PROVIDER_FLAG_PERSISTENT,
    FWPM_SESSION0, FWPM_SUBLAYER0, FWPM_SUBLAYER_FLAG_PERSISTENT, FWP_ACTION_BLOCK,
    FWP_ACTRL_MATCH_FILTER, FWP_BYTE_BLOB, FWP_CONDITION_VALUE0, FWP_CONDITION_VALUE0_0,
    FWP_MATCH_EQUAL, FWP_SECURITY_DESCRIPTOR_TYPE,
};
use windows_sys::Win32::Security::Authorization::{
    BuildExplicitAccessWithNameW, BuildSecurityDescriptorW, EXPLICIT_ACCESS_W, GRANT_ACCESS,
};
use windows_sys::Win32::Security::PSECURITY_DESCRIPTOR;
use windows_sys::Win32::System::Threading::INFINITE;

use super::wide;

/// `RPC_C_AUTHN_DEFAULT`: the engine picks the authentication service.
const RPC_C_AUTHN_DEFAULT: u32 = 0xFFFF_FFFF;

const NAME: &str = "Ember Windows Sandbox";

// Ember's own persistent WFP identities; changing one orphans the objects made with it.
const PROVIDER_KEY: GUID = GUID::from_u128(0x9b85b490_c6e9_d2f1_4433_2f2db2f618db);
const SUBLAYER_KEY: GUID = GUID::from_u128(0xe92991ef_3f3f_cb69_86f0_267c9cddc7ce);

/// One block filter: its key, name and layer.
pub struct FilterSpec {
    pub key: GUID,
    pub name: &'static str,
    pub layer: GUID,
}

/// The block filters, each matching only the offline accounts (`ALE_USER_ID`).
pub const FILTERS: &[FilterSpec] = &[
    FilterSpec {
        key: GUID::from_u128(0x7d168ca6_a3a4_e88c_c420_8cd7d855c5f7),
        name: "ember_sandbox_offline_connect_v4",
        layer: FWPM_LAYER_ALE_AUTH_CONNECT_V4,
    },
    FilterSpec {
        key: GUID::from_u128(0x98482641_f23a_6e47_6f2b_c337a1b0f6a3),
        name: "ember_sandbox_offline_connect_v6",
        layer: FWPM_LAYER_ALE_AUTH_CONNECT_V6,
    },
    FilterSpec {
        key: GUID::from_u128(0x0cdcf460_0502_2eb2_c499_f0f8d53a47a9),
        name: "ember_sandbox_offline_accept_v4",
        layer: FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V4,
    },
    FilterSpec {
        key: GUID::from_u128(0x4da852b4_3974_6228_17e8_b652d3a09049),
        name: "ember_sandbox_offline_accept_v6",
        layer: FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V6,
    },
    FilterSpec {
        key: GUID::from_u128(0x282f9d87_6116_3f7d_8831_0d10c37fc7ac),
        name: "ember_sandbox_offline_bind_v4",
        layer: FWPM_LAYER_ALE_RESOURCE_ASSIGNMENT_V4,
    },
    FilterSpec {
        key: GUID::from_u128(0x3b9ca916_4332_d4c7_ae7d_fc10e935bb6b),
        name: "ember_sandbox_offline_bind_v6",
        layer: FWPM_LAYER_ALE_RESOURCE_ASSIGNMENT_V6,
    },
];

fn check(result: u32, what: &str, allowed: &[i32]) -> io::Result<()> {
    if result == 0 || allowed.iter().any(|a| *a as u32 == result) {
        Ok(())
    } else {
        Err(io::Error::other(format!("{what} failed: 0x{result:08X}")))
    }
}

/// Installs (or replaces) the block filters for `accounts`, in one transaction (codex-rs
/// `install_wfp_filters_for_account`), and answers how many it installed.
pub fn install(accounts: &[&str]) -> io::Result<usize> {
    let engine = Engine::open()?;
    let mut transaction = engine.begin()?;
    let name = wide(NAME);
    let mut provider_key = PROVIDER_KEY;
    let provider = FWPM_PROVIDER0 {
        providerKey: PROVIDER_KEY,
        displayData: FWPM_DISPLAY_DATA0 {
            name: name.as_ptr() as *mut _,
            description: null_mut(),
        },
        flags: FWPM_PROVIDER_FLAG_PERSISTENT,
        ..Default::default()
    };
    // SAFETY: an open engine and a provider whose strings outlive the call.
    check(
        unsafe { FwpmProviderAdd0(engine.0, &provider, null_mut()) },
        "FwpmProviderAdd0",
        &[FWP_E_ALREADY_EXISTS],
    )?;
    let sublayer = FWPM_SUBLAYER0 {
        subLayerKey: SUBLAYER_KEY,
        displayData: FWPM_DISPLAY_DATA0 {
            name: name.as_ptr() as *mut _,
            description: null_mut(),
        },
        flags: FWPM_SUBLAYER_FLAG_PERSISTENT,
        providerKey: &mut provider_key,
        weight: 0x8000,
        ..Default::default()
    };
    // SAFETY: as above.
    check(
        unsafe { FwpmSubLayerAdd0(engine.0, &sublayer, null_mut()) },
        "FwpmSubLayerAdd0",
        &[FWP_E_ALREADY_EXISTS],
    )?;

    let users = UserCondition::for_accounts(accounts)?;
    for spec in FILTERS {
        // SAFETY: an open engine and a key.
        check(
            unsafe { FwpmFilterDeleteByKey0(engine.0, &spec.key) },
            "FwpmFilterDeleteByKey0",
            &[FWP_E_FILTER_NOT_FOUND, FWP_E_NOT_FOUND],
        )?;
        let filter_name = wide(spec.name);
        let mut condition = FWPM_FILTER_CONDITION0 {
            fieldKey: FWPM_CONDITION_ALE_USER_ID,
            matchType: FWP_MATCH_EQUAL,
            conditionValue: FWP_CONDITION_VALUE0 {
                r#type: FWP_SECURITY_DESCRIPTOR_TYPE,
                Anonymous: FWP_CONDITION_VALUE0_0 {
                    sd: &users.blob as *const FWP_BYTE_BLOB as *mut FWP_BYTE_BLOB,
                },
            },
        };
        let mut filter = FWPM_FILTER0 {
            filterKey: spec.key,
            displayData: FWPM_DISPLAY_DATA0 {
                name: filter_name.as_ptr() as *mut _,
                description: null_mut(),
            },
            flags: FWPM_FILTER_FLAG_PERSISTENT,
            providerKey: &mut provider_key,
            layerKey: spec.layer,
            subLayerKey: SUBLAYER_KEY,
            numFilterConditions: 1,
            filterCondition: &mut condition,
            action: FWPM_ACTION0 {
                r#type: FWP_ACTION_BLOCK,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut id = 0u64;
        // SAFETY: an open engine and a filter whose pointers outlive the call.
        check(
            unsafe { FwpmFilterAdd0(engine.0, &mut filter, null_mut(), &mut id) },
            spec.name,
            &[],
        )?;
    }
    transaction.commit()?;
    Ok(FILTERS.len())
}

/// An open WFP engine session, closed on drop.
struct Engine(HANDLE);

impl Engine {
    fn open() -> io::Result<Engine> {
        let name = wide(NAME);
        let session = FWPM_SESSION0 {
            displayData: FWPM_DISPLAY_DATA0 {
                name: name.as_ptr() as *mut _,
                description: null_mut(),
            },
            txnWaitTimeoutInMSec: INFINITE,
            ..Default::default()
        };
        let mut handle: HANDLE = null_mut();
        // SAFETY: the local engine, a session description and an out handle.
        check(
            unsafe { FwpmEngineOpen0(null(), RPC_C_AUTHN_DEFAULT, null(), &session, &mut handle) },
            "FwpmEngineOpen0",
            &[],
        )?;
        Ok(Engine(handle))
    }

    fn begin(&self) -> io::Result<Transaction<'_>> {
        // SAFETY: an open engine.
        check(
            unsafe { FwpmTransactionBegin0(self.0, 0) },
            "FwpmTransactionBegin0",
            &[],
        )?;
        Ok(Transaction {
            engine: self,
            committed: false,
        })
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // SAFETY: the engine this value opened.
        unsafe { FwpmEngineClose0(self.0) };
    }
}

/// A transaction that aborts unless committed.
struct Transaction<'a> {
    engine: &'a Engine,
    committed: bool,
}

impl Transaction<'_> {
    fn commit(&mut self) -> io::Result<()> {
        // SAFETY: the engine's open transaction.
        check(
            unsafe { FwpmTransactionCommit0(self.engine.0) },
            "FwpmTransactionCommit0",
            &[],
        )?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        if !self.committed {
            // SAFETY: the engine's open transaction.
            unsafe { FwpmTransactionAbort0(self.engine.0) };
        }
    }
}

/// The security descriptor an `ALE_USER_ID` condition matches: `FWP_ACTRL_MATCH_FILTER`
/// granted to each account (codex-rs `UserMatchCondition`).
struct UserCondition {
    descriptor: PSECURITY_DESCRIPTOR,
    blob: FWP_BYTE_BLOB,
}

impl UserCondition {
    fn for_accounts(accounts: &[&str]) -> io::Result<UserCondition> {
        let names: Vec<Vec<u16>> = accounts.iter().map(wide).collect();
        let mut entries: Vec<EXPLICIT_ACCESS_W> = Vec::with_capacity(names.len());
        for name in &names {
            // SAFETY: a zeroed entry filled in by the call; the name outlives the descriptor build.
            let mut entry: EXPLICIT_ACCESS_W = unsafe { std::mem::zeroed() };
            unsafe {
                BuildExplicitAccessWithNameW(
                    &mut entry,
                    name.as_ptr(),
                    FWP_ACTRL_MATCH_FILTER,
                    GRANT_ACCESS,
                    0,
                )
            };
            entries.push(entry);
        }
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        let mut size = 0u32;
        // SAFETY: the entries above and out pointers; the descriptor is freed on drop.
        let code = unsafe {
            BuildSecurityDescriptorW(
                null(),
                null(),
                entries.len() as u32,
                entries.as_ptr(),
                0,
                null(),
                null_mut(),
                &mut size,
                &mut descriptor,
            )
        };
        if code != 0 {
            return Err(io::Error::other(format!(
                "BuildSecurityDescriptorW for {} failed: error {code}",
                accounts.join(", ")
            )));
        }
        Ok(UserCondition {
            descriptor,
            blob: FWP_BYTE_BLOB {
                size,
                data: descriptor as *mut u8,
            },
        })
    }
}

impl Drop for UserCondition {
    fn drop(&mut self) {
        if !self.descriptor.is_null() {
            // SAFETY: allocated by BuildSecurityDescriptorW.
            unsafe { LocalFree(self.descriptor as HLOCAL) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_x9l_windows_network_filters_cover_every_ale_layer_once() {
        let layers: Vec<u128> = FILTERS.iter().map(|f| guid(f.layer)).collect();
        for layer in [
            FWPM_LAYER_ALE_AUTH_CONNECT_V4,
            FWPM_LAYER_ALE_AUTH_CONNECT_V6,
            FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V4,
            FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V6,
            FWPM_LAYER_ALE_RESOURCE_ASSIGNMENT_V4,
            FWPM_LAYER_ALE_RESOURCE_ASSIGNMENT_V6,
        ] {
            assert_eq!(layers.iter().filter(|l| **l == guid(layer)).count(), 1);
        }
        let mut keys: Vec<u128> = FILTERS
            .iter()
            .map(|f| guid(f.key))
            .chain([guid(PROVIDER_KEY), guid(SUBLAYER_KEY)])
            .collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), FILTERS.len() + 2);
    }

    fn guid(g: GUID) -> u128 {
        ((g.data1 as u128) << 96)
            | ((g.data2 as u128) << 80)
            | ((g.data3 as u128) << 64)
            | u64::from_be_bytes(g.data4) as u128
    }
}
