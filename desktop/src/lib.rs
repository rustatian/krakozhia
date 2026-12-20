pub mod api;
pub mod assets;
pub mod macos_window;
pub mod pb {
    tonic::include_proto!("krakozhia.v1");
}
pub mod state;
#[cfg(test)]
pub(crate) mod test_support;
pub mod theme;
pub mod ui;
