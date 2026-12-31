use hub_client::{Client, local};
use std::{io::BufReader, time::Duration};

fn main() -> Result<(), String> {
    let timeout = Duration::from_secs(10);
    let home = local::data_dir().map_err(|error| error.to_string())?;
    let stream = local::connect(&home, timeout)
        .map_err(|error| error.to_string())?
        .ok_or("Hub service not listening")?;
    stream.set_read_timeout(Some(timeout)).map_err(|error| error.to_string())?;
    stream.set_write_timeout(Some(timeout)).map_err(|error| error.to_string())?;
    let peer = stream.peer_pid();
    let reader = BufReader::new(stream.try_clone().map_err(|error| error.to_string())?);
    let mut client = Client::new(reader, stream);
    let welcome = client.hello_g08().map_err(|error| format!("{error:?}"))?;
    if welcome.app_version != "1.7.0" || welcome.version != "1.9" || peer == 0 {
        return Err("Unexpected server identity or protocol".to_string());
    }
    println!(
        "PASS Ferron vendor client IPC {} Hub {} peer {peer}",
        welcome.version, welcome.app_version
    );
    Ok(())
}
