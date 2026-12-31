mod address;
mod connection;
mod messages;
mod protocol;
mod server;
mod sftp;
mod suspicion;
#[cfg(test)]
mod tests;
mod watched;

pub use address::has_password;
pub use sftp::{Servers, Sftp};
