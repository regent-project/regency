//! The api API as prost types and tonic client stubs (D14, D42). The
//! transport is the caller's: gRPC-Web in the browser, a tonic channel in
//! regencyctl.

pub mod api {
    tonic::include_proto!("regency.v1");
}
