//! "Open folders in Arke": Arke stands in for the system's file manager, so folders other
//! programs open (and their "Show in folder") show in Arke.
//!
//! What shared code needs of it: [`OpenRequest`], a folder the system's file manager would have
//! shown, and the entry points main.rs starts, follows the setting with and stops. On Windows
//! (`platform/windows/`) these are the folder handler registration (`folder_handler.rs`), the COM
//! class the folder verbs call (`folder_com.rs`), a watcher that takes over File Explorer's new
//! windows (`takeover.rs`), a Win+E hook (`e_hook.rs`) and a stand-in shell window that collects
//! what a "Show in folder" caller selects (`openinfolder.rs`).

pub(crate) use arke_platform::takeover::OpenRequest;

// The watcher for the system file manager's new windows; requests arrive on its channel.
#[cfg(windows)]
pub(crate) use super::windows::takeover::Watcher;

// The system's "open the file manager" key, where it skips the registration (Windows: Win+E
// with File Explorer's direct launch): a hook that takes it, and whether it is needed.
#[cfg(windows)]
pub(crate) use super::windows::e_hook::{
    Hook as KeyHook, direct_launch_active as key_skips_handler,
};

// The system calling the resident Arke to open folders (Windows: the folder verbs' COM class):
// answering while resident, passing calls on when started for them while another Arke is
// resident, and the argument the system starts Arke with for that.
#[cfg(windows)]
pub(crate) use super::windows::folder_com::{
    forward_until_idle, is_embedding_arg as is_server_start_arg, serve,
};

// "Show in folder" while Arke is the folder handler: what the caller selects, collected for the
// running Arke.
#[cfg(windows)]
pub(crate) use super::windows::openinfolder::{
    Linger as ShowInFolder, start as catch_show_in_folder,
};

// The registration that makes Arke the file manager: whether this process may touch it, keeping
// it in step with the setting, `--restore-explorer`, and what it is now (for a bug report).
#[cfg(windows)]
pub(crate) use super::windows::folder_handler::{
    describe as describe_registration, follow_registration, restore_cli,
    shell_allowed as registration_allowed,
};
