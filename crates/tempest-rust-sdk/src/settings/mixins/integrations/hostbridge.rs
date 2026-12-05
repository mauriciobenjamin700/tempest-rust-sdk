//! `HostBridgeSettings`: what the host bridge may reach, and the agent it
//! forwards to.

use crate::python::strip;
use crate::settings::{HostBridgeKwargs, RemoteHostBridgeKwargs, SecretStr, Settings};

/// Host control configuration: the Python `HostBridgeSettings`. Each field
/// reads the variable of the same name in upper case.
///
/// `HOST_ALLOWED_BASE_PATHS` has no permissive default: empty denies every
/// path. A `HOST_BRIDGE_URL` without `HOST_BRIDGE_TOKEN` refuses the
/// build, since the agent would refuse every call.
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
#[settings(model_validator = Self::require_host_bridge_token)]
pub struct HostBridgeSettings {
    /// `HOST_ALLOWED_BASE_PATHS`: directories the file surface may reach,
    /// as JSON. Default: `[]`.
    #[settings(default)]
    pub host_allowed_base_paths: Vec<String>,
    /// `HOST_POWERSHELL_BINARY`. Default: `powershell.exe`.
    #[settings(default = "powershell.exe")]
    pub host_powershell_binary: String,
    /// `HOST_CMD_BINARY`. Default: `cmd.exe`.
    #[settings(default = "cmd.exe")]
    pub host_cmd_binary: String,
    /// `HOST_COMMAND_TIMEOUT`: seconds a command may run when the caller
    /// names none. Default: `30`.
    #[settings(default = 30, ge = 1)]
    pub host_command_timeout: i64,
    /// `HOST_MAX_FILE_READ_BYTES`: ceiling of one read. Default: 10 MiB.
    #[settings(default = 10 * 1024 * 1024, ge = 1)]
    pub host_max_file_read_bytes: i64,
    /// `HOST_BRIDGE_URL`: origin of a host agent to forward every call to;
    /// empty acts on this machine. Default: `""`.
    #[settings(default)]
    pub host_bridge_url: String,
    /// `HOST_BRIDGE_TOKEN`: the shared secret the agent checks. Required
    /// with `HOST_BRIDGE_URL`. Default: empty.
    #[settings(default)]
    pub host_bridge_token: SecretStr,
}

impl HostBridgeSettings {
    /// Refuse an agent URL configured without its token.
    fn require_host_bridge_token(&self) -> Result<(), String> {
        if !strip(&self.host_bridge_url).is_empty()
            && strip(self.host_bridge_token.get_secret_value()).is_empty()
        {
            return Err(
                "HOST_BRIDGE_URL is set but HOST_BRIDGE_TOKEN is empty: the host agent \
                        refuses every request without its shared secret."
                    .to_owned(),
            );
        }
        Ok(())
    }

    /// The local bridge's configuration.
    #[must_use]
    pub fn hostbridge_kwargs(&self) -> HostBridgeKwargs {
        HostBridgeKwargs {
            allowed_base_paths: self.host_allowed_base_paths.clone(),
            powershell_binary: self.host_powershell_binary.clone(),
            cmd_binary: self.host_cmd_binary.clone(),
            default_command_timeout: self.host_command_timeout,
            max_file_read_bytes: self.host_max_file_read_bytes,
        }
    }

    /// The remote bridge's options, with the token revealed.
    #[must_use]
    pub fn remote_hostbridge_kwargs(&self) -> RemoteHostBridgeKwargs {
        RemoteHostBridgeKwargs {
            base_url: self.host_bridge_url.clone(),
            token: self.host_bridge_token.get_secret_value().to_owned(),
            default_command_timeout: self.host_command_timeout,
        }
    }
}
