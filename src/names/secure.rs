//! A client that has come over https. We decrypt here and give the virtual machine the other end of an ordinary
//! connection: from there a request goes the same way as over http. The program in a container learns about https
//! from the header X-Forwarded-Proto, as behind any reverse proxy, or it would send the browser from https to http.

use std::{
    io::{Error, ErrorKind, Read, Result, Write},
    mem::take,
    net::TcpStream,
    sync::Arc,
};

use rustls::{ServerConfig, ServerConnection};

use crate::{
    carry::{CLIENT, SERVER, carry},
    talk::{Talk, part},
};

const PROTO: &[u8] = b"X-Forwarded-Proto: https\r\n";

pub struct Client {
    socket: TcpStream,
    tls: ServerConnection,
    talk: Talk,
    /// Decrypted requests that the container has not received yet.
    asked: Vec<u8>,
}

impl Client {
    /// The handshake and the start of the first request, up to the name in it. The connection's own timeout applies.
    pub fn greet(socket: TcpStream, config: Arc<ServerConfig>) -> Result<Self> {
        let mut tls = ServerConnection::new(config).map_err(Error::other)?;
        tls.set_buffer_limit(None); // carry watches how much lies in it
        let mut client = Client { socket, tls, talk: Talk::default(), asked: Vec::new() };
        // The name is at the start of a request. A client that has sent this much without naming it is not a browser.
        while client.talk.host.is_none() && !client.talk.free() && client.asked.len() < 64 << 10 {
            client.tls.complete_io(&mut client.socket)?;
            if decrypt(&mut client.tls, &mut client.talk, &mut client.asked)? {
                return Err(ErrorKind::UnexpectedEof.into());
            }
        }
        Ok(client)
    }

    /// The name from the handshake and the name from the request.
    pub fn names(&self) -> (Option<&str>, Option<&str>) {
        (self.tls.server_name(), self.talk.host.as_deref())
    }

    /// Answers the client itself and says goodbye.
    pub fn answer(mut self, text: &str) -> Result<()> {
        self.tls.writer().write_all(text.as_bytes())?;
        self.tls.send_close_notify();
        while self.tls.wants_write() {
            self.tls.write_tls(&mut self.socket)?;
        }
        part(&self.socket)
    }

    /// Connects the client with the container.
    pub fn carry(mut self, container: TcpStream) -> Result<()> {
        let out = [Vec::new(), take(&mut self.asked)];
        let (mut tls, mut talk) = (self.tls, self.talk);
        carry(self.socket, container, out, |from, mut data, out| {
            let mut over = data.is_empty();
            if from == SERVER {
                tls.writer().write_all(data)?;
                if over {
                    tls.send_close_notify(); // without this the client would think that the answer was cut off
                }
            }
            // After the goodbye rustls takes no data, and without `over` the loop would not end.
            while from == CLIENT && !data.is_empty() && !over {
                tls.read_tls(&mut data)?;
                tls.process_new_packets().map_err(Error::other)?;
                over |= decrypt(&mut tls, &mut talk, &mut out[SERVER])?;
            }
            while tls.wants_write() {
                tls.write_tls(&mut out[CLIENT])?;
            }
            Ok(over)
        })
    }
}

/// Adds to `asked` what has been decrypted, and PROTO to each request. Returns true if the client has said goodbye.
fn decrypt(tls: &mut ServerConnection, talk: &mut Talk, asked: &mut Vec<u8>) -> Result<bool> {
    let mut data = Vec::new();
    let over = match tls.reader().read_to_end(&mut data) {
        Err(error) if error.kind() == ErrorKind::WouldBlock => false,
        Ok(_) => true,
        Err(error) if error.kind() == ErrorKind::UnexpectedEof => true, // just closed the connection, many do so
        Err(error) => return Err(error),
    };
    match talk.copy(&data, |line| [line, PROTO].concat(), asked) {
        true => Ok(over),
        false => Err(Error::other("a request to another name")),
    }
}
