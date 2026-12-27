//! Choose the full address first. PORT by itself has no host.
use std::{io, net::{Ipv4Addr, SocketAddr, TcpListener}};

fn address(value: impl Fn(&str) -> Option<String>) -> io::Result<SocketAddr> {
    let invalid = |e| io::Error::new(io::ErrorKind::InvalidInput, e);
    if let Some(full) = value("APP_BIND").or_else(|| value("APP_LISTEN")) {
        return full.parse().map_err(invalid);
    }
    if let Some(port) = value("PORT") {
        let port = port.parse::<u16>().map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        return Ok((Ipv4Addr::LOCALHOST, port).into());
    }
    Ok((Ipv4Addr::LOCALHOST, 8080).into())
}

pub fn bind() -> io::Result<TcpListener> {
    TcpListener::bind(address(|name| std::env::var(name).ok())?)
}

#[test]
fn respects_custom_and_standard_addresses() {
    let at = mote::test::address();
    let settings = |name: &str| match name {
        "APP_BIND" => Some(at.to_string()), // check_env.APP_BIND = "{listen}"
        "APP_LISTEN" => Some("127.0.0.1:8080".into()),
        "PORT" => Some(at.port().to_string()),
        _ => None,
    };
    assert_eq!(address(settings).unwrap(), at);
    assert_eq!(address(|name| (name != "APP_BIND").then(|| settings(name)).flatten()).unwrap().port(), 8080);
    assert_eq!(address(|name| (name == "PORT").then(|| at.port().to_string())).unwrap(), (Ipv4Addr::LOCALHOST, at.port()).into());
    assert!(address(|name| (name == "APP_LISTEN").then(|| "0.0.0.0:8080".into())).unwrap().ip().is_unspecified());
    assert!(address(|_| Some("wrong address".into())).is_err());
}
