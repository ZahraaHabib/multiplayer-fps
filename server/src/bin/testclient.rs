//! Headless test client for verifying the server & networking layer.
//!
//! It is NOT the real game client (that is Person B's graphical app). It simply
//! connects, prints the ConnectAck and a few StateUpdates, walks forward a bit,
//! fires once, then disconnects — enough to prove the UDP protocol end-to-end.
//!
//! Usage:
//!   testclient [SERVER_ADDR] [NAME]
//!
//! Defaults: 127.0.0.1:34254, name "tester".

use std::net::UdpSocket;
use std::time::{Duration, Instant};

use shared::protocol::{decode, encode, ClientMessage, PlayerInput, ServerMessage};

fn main() {
    let server = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:34254".to_string());
    let name = std::env::args().nth(2).unwrap_or_else(|| "tester".to_string());

    let socket = UdpSocket::bind("0.0.0.0:0").expect("bind local socket");
    socket
        .connect(&server)
        .unwrap_or_else(|e| panic!("connect to {server}: {e}"));
    socket
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();

    println!("Connecting to {server} as '{name}' ...");

    // --- Reliable connect: resend until we get a ConnectAck. ---
    let connect = encode(&ClientMessage::Connect { name: name.clone() });
    let mut my_id = None;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut buf = [0u8; 4096];

    while my_id.is_none() && Instant::now() < deadline {
        socket.send(&connect).ok();
        if let Ok(n) = socket.recv(&mut buf) {
            match decode::<ServerMessage>(&buf[..n]) {
                Some(ServerMessage::ConnectAck {
                    player_id,
                    maze,
                    tick_rate,
                }) => {
                    println!(
                        "Connected! id={player_id}, level='{}' {}x{}, {} spawns, tick {}Hz",
                        maze.name, maze.width, maze.height, maze.spawns.len(), tick_rate
                    );
                    my_id = Some(player_id);
                }
                Some(ServerMessage::ConnectDenied { reason }) => {
                    eprintln!("Connection denied: {reason}");
                    return;
                }
                _ => {}
            }
        }
    }

    let Some(my_id) = my_id else {
        eprintln!("No ConnectAck within 5s — is the server running at {server}?");
        return;
    };

    // --- Play for a few seconds: walk forward, fire once, print snapshots. ---
    let mut seq = 0u32;
    let mut updates_seen = 0u64;
    let mut last_tick = 0u64;
    let run_until = Instant::now() + Duration::from_secs(3);

    while Instant::now() < run_until {
        seq += 1;
        let input = PlayerInput {
            forward: 1.0,
            strafe: 0.0,
            turn: 0.2,
            shoot: seq == 30, // fire a single shot mid-run
            dt: 1.0 / 60.0,
        };
        socket
            .send(&encode(&ClientMessage::Input { seq, input }))
            .ok();

        if let Ok(n) = socket.recv(&mut buf) {
            if let Some(ServerMessage::StateUpdate { tick, players, events }) =
                decode::<ServerMessage>(&buf[..n])
            {
                updates_seen += 1;
                last_tick = tick;
                if !events.is_empty() {
                    println!("tick {tick}: events {events:?}");
                }
                if let Some(me) = players.iter().find(|p| p.id == my_id) {
                    if updates_seen % 20 == 0 {
                        println!(
                            "tick {tick}: pos=({:.2},{:.2}) angle={:.2} hp={} players_online={}",
                            me.pos.x, me.pos.y, me.angle, me.health, players.len()
                        );
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(16));
    }

    socket.send(&encode(&ClientMessage::Disconnect)).ok();
    println!(
        "Done. Saw {updates_seen} state updates (last tick {last_tick}). Disconnected cleanly."
    );
}
