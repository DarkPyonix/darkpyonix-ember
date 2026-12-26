//! The extensions of the user's VS Code as the main server resolved them (SPEC FR-L31.14b (3),
//! #1484): `GET /api/editor/vscode-extensions` and the owner's four actions. The shapes follow
//! the server's `vscode_extensions::State`.

use http::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{seg, Api, ApiResult};

const PATH: &str = "/editor/vscode-extensions";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VscodeSource {
    OpenVsx,
    Github,
    Alternative,
    VscodeOnly,
}

/// One id of the user's VS Code and how it resolved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VscodeEntry {
    pub id: String,
    /// The version in the user's VS Code.
    pub installed: String,
    pub source: VscodeSource,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub alternative: Option<String>,
    #[serde(default)]
    pub confirmed_by: Option<String>,
    #[serde(default)]
    pub confirmed_at: Option<i64>,
}

/// An extension the owner removed; later reads leave it out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VscodeExcluded {
    pub id: String,
    pub removed_by: String,
    pub removed_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VscodeExtensions {
    pub source_computer: String,
    #[serde(default)]
    pub read_at: Option<i64>,
    #[serde(default)]
    pub read_error: Option<String>,
    #[serde(default)]
    pub entries: Vec<VscodeEntry>,
    #[serde(default)]
    pub excluded: Vec<VscodeExcluded>,
}

impl Api {
    /// `GET /api/editor/vscode-extensions`.
    pub async fn vscode_extensions(&self) -> ApiResult<VscodeExtensions> {
        Self::decode(self.send(Method::GET, PATH, None).await?)
    }

    /// `PUT /api/editor/vscode-extensions/source` (owner): read the list from `computer`.
    pub async fn set_vscode_source(&self, computer: &str) -> ApiResult<VscodeExtensions> {
        Self::decode(self.send(Method::PUT, &format!("{PATH}/source"), Some(json!({ "computer": computer }))).await?)
    }

    /// `POST /api/editor/vscode-extensions/refresh` (owner): read the list again.
    pub async fn refresh_vscode_extensions(&self) -> ApiResult<VscodeExtensions> {
        Self::decode(self.send(Method::POST, &format!("{PATH}/refresh"), None).await?)
    }

    /// `POST /api/editor/vscode-extensions/{id}/confirm` (owner): use a GitHub release.
    pub async fn confirm_vscode_extension(&self, id: &str) -> ApiResult<VscodeExtensions> {
        Self::decode(self.send(Method::POST, &format!("{PATH}/{}/confirm", seg(id)), None).await?)
    }

    /// `DELETE /api/editor/vscode-extensions/excluded/{id}` (owner): lift the exclusion.
    pub async fn unexclude_vscode_extension(&self, id: &str) -> ApiResult<VscodeExtensions> {
        Self::decode(self.send(Method::DELETE, &format!("{PATH}/excluded/{}", seg(id)), None).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The server's answer as `vscode_extensions::State` writes it (fields the client does not
    /// use, such as `sha256` and `confirmed_repos`, are ignored).
    #[test]
    fn fr_l31_14b_reads_the_server_state() {
        let body = r#"{"source_computer":"local","read_at":1,"read_error":null,
            "entries":[
              {"id":"rust-lang.rust-analyzer","installed":"0.3.2400","source":"open_vsx","version":"0.3.2500","repo":null,"vsix_url":null,"sha256":null,"alternative":null,"confirmed_by":null,"confirmed_at":null},
              {"id":"acme.release-only","installed":"2.0.0","source":"github","version":"2.1.0","repo":"acme/release-only","vsix_url":"https://github.com/x","sha256":"ab","alternative":null,"confirmed_by":"owner","confirmed_at":5},
              {"id":"ms-python.vscode-pylance","installed":"2025.1.1","source":"alternative","alternative":"detachhead.basedpyright"},
              {"id":"ms-vscode.cpptools","installed":"1.22.0","source":"vscode_only"}],
            "confirmed_repos":["acme/release-only"],
            "excluded":[{"id":"x.y","removed_by":"owner","removed_at":9}]}"#;
        let st: VscodeExtensions = serde_json::from_str(body).unwrap();
        assert_eq!(st.source_computer, "local");
        assert_eq!(
            st.entries.iter().map(|e| e.source).collect::<Vec<_>>(),
            vec![VscodeSource::OpenVsx, VscodeSource::Github, VscodeSource::Alternative, VscodeSource::VscodeOnly]
        );
        assert_eq!(st.entries[1].confirmed_by.as_deref(), Some("owner"));
        assert_eq!(st.entries[2].alternative.as_deref(), Some("detachhead.basedpyright"));
        assert_eq!(st.excluded[0].removed_by, "owner");
    }
}
