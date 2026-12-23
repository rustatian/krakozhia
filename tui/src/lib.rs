pub mod api;
pub mod diff;
pub mod pb {
    tonic::include_proto!("krakozhia.v1");
}
pub mod rex;
pub mod state;
pub mod ui;
