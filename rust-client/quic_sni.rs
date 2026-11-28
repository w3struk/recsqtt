//! Разбор SNI из первого QUIC Initial.
//!
//! Клиент шлёт ClientHello в первом Initial-пакете, и это единственное место,
//! где домен виден до выбора маршрута. Пакет шифруется ключом, выведенным из
//! DCID по RFC 9001: снять header protection, расшифровать AES-128-GCM,
//! разобрать CRYPTO-фрейм и ClientHello. Никакой сессии для этого не нужно.
//!
//! Поддержаны QUIC v1 (RFC 9000/9001) и v2 (RFC 9369). ClientHello, разбитый
//! на несколько Initial-пакетов, в этом проходе не собирается: SNI обычно
//! попадает в первый фрагмент, остальное считается промахом.

use aes::cipher::{Array, BlockCipherEncrypt, KeyInit};
use aws_lc_rs::aead::{AES_128_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use hkdf::Hkdf;
use sha2::Sha256;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

const VERSION_1: u32 = 0x0000_0001;
const VERSION_2: u32 = 0x6b33_43cf;
const SALT_V1: [u8; 20] = [
    0x38, 0x76, 0x2c, 0xf7, 0xf5, 0x59, 0x34, 0xb3, 0x4d, 0x17, 0x9a, 0xe6, 0xa4, 0xc8, 0x0c, 0xad,
    0xcc, 0xbb, 0x7f, 0x0a,
];
const SALT_V2: [u8; 20] = [
    0x0d, 0xed, 0xe3, 0xde, 0xf7, 0x00, 0xa6, 0xdb, 0x81, 0x93, 0x81, 0xbe, 0x6e, 0x26, 0x9d, 0xcb,
    0xf9, 0xbd, 0x2e, 0xd9,
];

const KEY_CACHE_CAP: usize = 128;
const KEY_CACHE_TTL: Duration = Duration::from_secs(10);
const FRAGMENT_TTL: Duration = Duration::from_secs(3);
const FRAGMENT_CAP: usize = 64;

/// Ключи Initial для DCID: один и тот же DCID живёт всё соединение, а
/// ретрансмиссии Initial приходят с теми же ключами.
type CacheKey = (u32, Vec<u8>);
type KeyCache = Mutex<HashMap<CacheKey, (InitialKeys, Instant)>>;
type FragmentCache = Mutex<HashMap<CacheKey, Fragments>>;

static KEY_CACHE: LazyLock<KeyCache> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Фрагменты CRYPTO по DCID: ClientHello с постквантовым key share не влезает
/// в один Initial и приходит частями.
static FRAGMENTS: LazyLock<FragmentCache> = LazyLock::new(|| Mutex::new(HashMap::new()));

struct Fragments {
    chunks: Vec<(u64, Vec<u8>)>,
    expires: Instant,
}

#[cfg(test)]
pub(crate) fn reset_caches() {
    if let Ok(mut cache) = KEY_CACHE.lock() {
        cache.clear();
    }
    if let Ok(mut cache) = FRAGMENTS.lock() {
        cache.clear();
    }
}

#[derive(Clone, Copy)]
struct InitialKeys {
    key: [u8; 16],
    iv: [u8; 12],
    hp: [u8; 16],
}

/// SNI из IP-пакета с QUIC Initial на 443 и адрес назначения.
pub fn sni_from_ip_packet(packet: &[u8]) -> Option<(String, IpAddr)> {
    let (payload, dst) = udp_payload(packet)?;
    let sni = sni_from_datagram(payload)?;
    Some((sni, dst))
}

fn udp_payload(packet: &[u8]) -> Option<(&[u8], IpAddr)> {
    let version = packet.first().map(|byte| byte >> 4)?;
    let (ihl, protocol, total_len, dst_ip) = match version {
        4 => {
            if packet.len() < 20 {
                return None;
            }
            let ihl = (packet[0] & 0x0f) as usize * 4;
            if ihl < 20 || ihl > packet.len() {
                return None;
            }
            let protocol = packet[9];
            let total_len = u16::from_be_bytes([packet[2], packet[3]]) as usize;
            let dst = Ipv4Addr::new(packet[16], packet[17], packet[18], packet[19]);
            (ihl, protocol, total_len.min(packet.len()), IpAddr::V4(dst))
        }
        6 => {
            if packet.len() < 40 {
                return None;
            }
            let protocol = packet[6];
            let payload_len = u16::from_be_bytes([packet[4], packet[5]]) as usize;
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&packet[24..40]);
            (
                40,
                protocol,
                (40 + payload_len).min(packet.len()),
                IpAddr::V6(Ipv6Addr::from(octets)),
            )
        }
        _ => return None,
    };
    if protocol != 17 || total_len < ihl + 8 {
        return None;
    }
    let udp = &packet[ihl..total_len];
    let dst_port = u16::from_be_bytes([udp[2], udp[3]]);
    if dst_port != 443 {
        return None;
    }
    let udp_len = u16::from_be_bytes([udp[4], udp[5]]) as usize;
    if udp_len < 8 || udp_len > udp.len() {
        return None;
    }
    Some((&udp[8..udp_len], dst_ip))
}

fn sni_from_datagram(datagram: &[u8]) -> Option<String> {
    if datagram.len() < 40 {
        return None;
    }
    let first = datagram[0];
    // Long header, fixed bit, Initial.
    if first & 0x80 == 0 || first & 0x40 == 0 {
        return None;
    }
    let version = u32::from_be_bytes([datagram[1], datagram[2], datagram[3], datagram[4]]);
    let initial_type = match version {
        VERSION_1 => 0b00,
        VERSION_2 => 0b01,
        _ => return None,
    };
    if (first >> 4) & 0x03 != initial_type {
        return None;
    }

    let mut position = 5usize;
    let dcid_len = *datagram.get(position)? as usize;
    position += 1;
    if dcid_len > 20 {
        return None;
    }
    let dcid = datagram.get(position..position + dcid_len)?;
    position += dcid_len;
    let scid_len = *datagram.get(position)? as usize;
    position += 1;
    if scid_len > 20 {
        return None;
    }
    position += scid_len;
    // Token Length + Token: после Retry они непустые, и без них смещение
    // packet number уедет.
    let token_len = read_varint(datagram, &mut position)? as usize;
    if token_len > datagram.len().saturating_sub(position) {
        return None;
    }
    position += token_len;
    let length = read_varint(datagram, &mut position)? as usize;
    let pn_offset = position;
    if length < 1 || pn_offset + length > datagram.len() {
        return None;
    }

    let keys = cached_initial_keys(version, dcid)?;
    let sample = datagram.get(pn_offset + 4..pn_offset + 20)?;
    let hp_key = Array::from(keys.hp);
    let cipher = aes::Aes128::new(&hp_key);
    let mut block = Array::from(<[u8; 16]>::try_from(sample).ok()?);
    cipher.encrypt_block(&mut block);
    let mask = block.as_slice();

    let mut header = datagram[..pn_offset].to_vec();
    header[0] ^= mask[0] & 0x0f;
    let pn_len = ((header[0] & 0x03) + 1) as usize;
    if pn_offset + pn_len > pn_offset + length {
        return None;
    }
    header.extend_from_slice(&datagram[pn_offset..pn_offset + pn_len]);
    for index in 0..pn_len {
        let last = header.len() - pn_len + index;
        header[last] ^= mask[1 + index];
    }
    let packet_number = header[header.len() - pn_len..]
        .iter()
        .fold(0u64, |value, byte| (value << 8) | u64::from(*byte));

    let payload_end = pn_offset + length;
    let mut ciphertext = datagram[header.len()..payload_end].to_vec();

    let mut nonce = keys.iv;
    let pn_bytes = packet_number.to_be_bytes();
    for index in 0..8 {
        nonce[4 + index] ^= pn_bytes[index];
    }
    let unbound = UnboundKey::new(&AES_128_GCM, &keys.key).ok()?;
    let key = LessSafeKey::new(unbound);
    let plaintext = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(header.as_slice()),
            &mut ciphertext,
        )
        .ok()?;

    let frames = crypto_frames(plaintext)?;
    sni_from_fragments(version, dcid, frames)
}

fn initial_keys(version: u32, dcid: &[u8]) -> Option<InitialKeys> {
    let (salt, prefix): (&[u8], &str) = match version {
        VERSION_1 => (&SALT_V1, "quic"),
        VERSION_2 => (&SALT_V2, "quicv2"),
        _ => return None,
    };
    let (initial_secret, _) = Hkdf::<Sha256>::extract(Some(salt), dcid);
    let client_secret = expand_label(initial_secret.as_slice(), "client in", 32)?;
    let key = expand_label(&client_secret, &format!("{prefix} key"), 16)?;
    let iv = expand_label(&client_secret, &format!("{prefix} iv"), 12)?;
    let hp = expand_label(&client_secret, &format!("{prefix} hp"), 16)?;
    Some(InitialKeys {
        key: key.try_into().ok()?,
        iv: iv.try_into().ok()?,
        hp: hp.try_into().ok()?,
    })
}

fn cached_initial_keys(version: u32, dcid: &[u8]) -> Option<InitialKeys> {
    let key = (version, dcid.to_vec());
    let now = Instant::now();
    if let Ok(cache) = KEY_CACHE.lock()
        && let Some((keys, expires)) = cache.get(&key)
        && *expires > now
    {
        return Some(*keys);
    }
    let keys = initial_keys(version, dcid)?;
    if let Ok(mut cache) = KEY_CACHE.lock() {
        cache.retain(|_, (_, expires)| *expires > now);
        if cache.len() >= KEY_CACHE_CAP
            && let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, (_, expires))| *expires)
                .map(|(key, _)| key.clone())
        {
            cache.remove(&oldest);
        }
        cache.insert(key, (keys, now + KEY_CACHE_TTL));
    }
    Some(keys)
}

fn expand_label(secret: &[u8], label: &str, length: usize) -> Option<Vec<u8>> {
    let hkdf = Hkdf::<Sha256>::from_prk(secret).ok()?;
    let full = format!("tls13 {label}");
    let mut info = Vec::with_capacity(4 + full.len());
    info.extend_from_slice(&(length as u16).to_be_bytes());
    info.push(full.len() as u8);
    info.extend_from_slice(full.as_bytes());
    info.push(0);
    let mut output = vec![0u8; length];
    hkdf.expand(&info, &mut output).ok()?;
    Some(output)
}

fn read_varint(buffer: &[u8], position: &mut usize) -> Option<u64> {
    let first = *buffer.get(*position)?;
    let length = 1usize << (first >> 6);
    if *position + length > buffer.len() {
        return None;
    }
    let mut value = u64::from(first & 0x3f);
    for index in 1..length {
        value = (value << 8) | u64::from(buffer[*position + index]);
    }
    *position += length;
    Some(value)
}

fn crypto_frames(plaintext: &[u8]) -> Option<Vec<(u64, Vec<u8>)>> {
    let mut frames = Vec::new();
    let mut position = 0usize;
    while position < plaintext.len() {
        let frame = read_varint(plaintext, &mut position)?;
        match frame {
            0x00 | 0x01 => {}
            0x06 => {
                let offset = read_varint(plaintext, &mut position)?;
                let length = read_varint(plaintext, &mut position)? as usize;
                let end = position + length;
                let data = plaintext.get(position..end)?.to_vec();
                position = end;
                frames.push((offset, data));
            }
            // ACK может прийти во втором Initial вместе с CRYPTO: пропускаем,
            // а не выбрасываем весь пакет.
            0x02 | 0x03 => {
                let _largest = read_varint(plaintext, &mut position)?;
                let _delay = read_varint(plaintext, &mut position)?;
                let ranges = read_varint(plaintext, &mut position)?;
                let _first = read_varint(plaintext, &mut position)?;
                for _ in 0..ranges {
                    let _gap = read_varint(plaintext, &mut position)?;
                    let _length = read_varint(plaintext, &mut position)?;
                }
                if frame == 0x03 {
                    let _ect0 = read_varint(plaintext, &mut position)?;
                    let _ect1 = read_varint(plaintext, &mut position)?;
                    let _ce = read_varint(plaintext, &mut position)?;
                }
            }
            _ => return None,
        }
    }
    Some(frames)
}

fn sni_from_fragments(version: u32, dcid: &[u8], fragments: Vec<(u64, Vec<u8>)>) -> Option<String> {
    for (offset, data) in &fragments {
        if *offset == 0
            && let Some(sni) = client_hello_sni(data)
        {
            return Some(sni);
        }
    }
    // ClientHello с постквантовым key share не влезает в один Initial:
    // складываем фрагменты по DCID и пробуем собрать.
    let mut cache = FRAGMENTS.lock().ok()?;
    let now = Instant::now();
    cache.retain(|_, entry| entry.expires > now);
    if cache.len() >= FRAGMENT_CAP
        && let Some(oldest) = cache
            .iter()
            .min_by_key(|(_, entry)| entry.expires)
            .map(|(key, _)| key.clone())
    {
        cache.remove(&oldest);
    }
    let key = (version, dcid.to_vec());
    let assembled = {
        let entry = cache.entry(key.clone()).or_insert_with(|| Fragments {
            chunks: Vec::new(),
            expires: now + FRAGMENT_TTL,
        });
        if entry.chunks.len() >= 8 {
            entry.chunks.clear();
        }
        entry.chunks.extend(fragments);
        entry.chunks.sort_by_key(|(offset, _)| *offset);
        assemble(&entry.chunks)
    };
    if assembled.is_some() {
        cache.remove(&key);
    }
    assembled.and_then(|handshake| client_hello_sni(&handshake))
}

fn assemble(chunks: &[(u64, Vec<u8>)]) -> Option<Vec<u8>> {
    let mut assembled = Vec::new();
    let mut expected = 0u64;
    for (offset, data) in chunks {
        if *offset > expected {
            return None;
        }
        let end = *offset + data.len() as u64;
        if end <= expected {
            continue;
        }
        let start = (expected - *offset) as usize;
        assembled.extend_from_slice(&data[start..]);
        expected = end;
        if assembled.len() >= 4 {
            let total = 4
                + (((assembled[1] as usize) << 16)
                    | ((assembled[2] as usize) << 8)
                    | assembled[3] as usize);
            if assembled.len() >= total {
                return Some(assembled);
            }
        }
    }
    None
}

fn client_hello_sni(handshake: &[u8]) -> Option<String> {
    // CRYPTO несёт сырое handshake-сообщение: 0x01 ClientHello и три байта длины.
    if handshake.first().copied()? != 0x01 || handshake.len() < 4 {
        return None;
    }
    let body_len =
        ((handshake[1] as usize) << 16) | ((handshake[2] as usize) << 8) | handshake[3] as usize;
    let body = handshake.get(4..4 + body_len)?;
    let mut position = 0usize;
    position += 2; // legacy_version
    position += 32; // random
    let session_id_len = *body.get(position)? as usize;
    position += 1 + session_id_len;
    let cipher_len = u16::from_be_bytes([*body.get(position)?, *body.get(position + 1)?]) as usize;
    position += 2 + cipher_len;
    let compression_len = *body.get(position)? as usize;
    position += 1 + compression_len;
    let extensions_len =
        u16::from_be_bytes([*body.get(position)?, *body.get(position + 1)?]) as usize;
    position += 2;
    let extensions = body.get(position..position + extensions_len)?;

    let mut cursor = 0usize;
    let mut server_name: Option<&[u8]> = None;
    let mut encrypted_client_hello = false;
    while cursor + 4 <= extensions.len() {
        let kind = u16::from_be_bytes([extensions[cursor], extensions[cursor + 1]]);
        let length = u16::from_be_bytes([extensions[cursor + 2], extensions[cursor + 3]]) as usize;
        cursor += 4;
        let data = extensions.get(cursor..cursor + length)?;
        if kind == 0 {
            server_name = Some(data);
        } else if kind == 0xfe0d {
            // ECH: внешний SNI — обманка, реальный домен скрыт.
            encrypted_client_hello = true;
        }
        cursor += length;
    }
    if encrypted_client_hello {
        return None;
    }
    let data = server_name?;
    // server_name: list_length, entry_type, name_length, name.
    if data.len() < 5 || data[2] != 0 {
        return None;
    }
    let name_len = u16::from_be_bytes([data[3], data[4]]) as usize;
    let name = data.get(5..5 + name_len)?;
    std::str::from_utf8(name).ok().map(str::to_owned)
}

#[cfg(test)]
pub(crate) fn rfc9001_client_initial() -> Vec<u8> {
    hex::decode(RFC9001_CLIENT_INITIAL).expect("hex RFC 9001")
}

#[cfg(test)]
const RFC9001_CLIENT_INITIAL: &str = "c000000001088394c8f03e5157080000449e7b9aec34d1b1c98dd7689fb8ec11d242b123dc9bd8bab936b47d92ec356c0bab7df5976d27cd449f63300099f3991c260ec4c60d17b31f8429157bb35a1282a643a8d2262cad67500cadb8e7378c8eb7539ec4d4905fed1bee1fc8aafba17c750e2c7ace01e6005f80fcb7df621230c83711b39343fa028cea7f7fb5ff89eac2308249a02252155e2347b63d58c5457afd84d05dfffdb20392844ae812154682e9cf012f9021a6f0be17ddd0c2084dce25ff9b06cde535d0f920a2db1bf362c23e596d11a4f5a6cf3948838a3aec4e15daf8500a6ef69ec4e3feb6b1d98e610ac8b7ec3faf6ad760b7bad1db4ba3485e8a94dc250ae3fdb41ed15fb6a8e5eba0fc3dd60bc8e30c5c4287e53805db059ae0648db2f64264ed5e39be2e20d82df566da8dd5998ccabdae053060ae6c7b4378e846d29f37ed7b4ea9ec5d82e7961b7f25a9323851f681d582363aa5f89937f5a67258bf63ad6f1a0b1d96dbd4faddfcefc5266ba6611722395c906556be52afe3f565636ad1b17d508b73d8743eeb524be22b3dcbc2c7468d54119c7468449a13d8e3b95811a198f3491de3e7fe942b330407abf82a4ed7c1b311663ac69890f4157015853d91e923037c227a33cdd5ec281ca3f79c44546b9d90ca00f064c99e3dd97911d39fe9c5d0b23a229a234cb36186c4819e8b9c5927726632291d6a418211cc2962e20fe47feb3edf330f2c603a9d48c0fcb5699dbfe5896425c5bac4aee82e57a85aaf4e2513e4f05796b07ba2ee47d80506f8d2c25e50fd14de71e6c418559302f939b0e1abd576f279c4b2e0feb85c1f28ff18f58891ffef132eef2fa09346aee33c28eb130ff28f5b766953334113211996d20011a198e3fc433f9f2541010ae17c1bf202580f6047472fb36857fe843b19f5984009ddc324044e847a4f4a0ab34f719595de37252d6235365e9b84392b061085349d73203a4a13e96f5432ec0fd4a1ee65accdd5e3904df54c1da510b0ff20dcc0c77fcb2c0e0eb605cb0504db87632cf3d8b4dae6e705769d1de354270123cb11450efc60ac47683d7b8d0f811365565fd98c4c8eb936bcab8d069fc33bd801b03adea2e1fbc5aa463d08ca19896d2bf59a071b851e6c239052172f296bfb5e72404790a2181014f3b94a4e97d117b438130368cc39dbb2d198065ae3986547926cd2162f40a29f0c3c8745c0f50fba3852e566d44575c29d39a03f0cda721984b6f440591f355e12d439ff150aab7613499dbd49adabc8676eef023b15b65bfc5ca06948109f23f350db82123535eb8a7433bdabcb909271a6ecbcb58b936a88cd4e8f2e6ff5800175f113253d8fa9ca8885c2f552e657dc603f252e1a8e308f76f0be79e2fb8f5d5fbbe2e30ecadd220723c8c0aea8078cdfcb3868263ff8f0940054da48781893a7e49ad5aff4af300cd804a6b6279ab3ff3afb64491c85194aab760d58a606654f9f4400e8b38591356fbf6425aca26dc85244259ff2b19c41b9f96f3ca9ec1dde434da7d2d392b905ddf3d1f9af93d1af5950bd493f5aa731b4056df31bd267b6b90a079831aaf579be0a39013137aac6d404f518cfd46840647e78bfe706ca4cf5e9c5453e9f7cfd2b8b4c8d169a44e55c88d4a9a7f9474241e221af44860018ab0856972e194cd934";

#[cfg(test)]
mod tests {
    use super::*;

    // RFC 9001 A.2: защищённый client Initial с ClientHello и SNI example.com.
    // RFC 9369 A.2: тот же ClientHello для QUIC v2.
    const RFC9369_V2_INITIAL: &str = "d76b3343cf088394c8f03e5157080000449ea0c95e82ffe67b6abcdb4298b485dd04de806071bf03dceebfa162e75d6c96058bdbfb127cdfcbf903388e99ad049f9a3dd4425ae4d0992cfff18ecf0fdb5a842d09747052f17ac2053d21f57c5d250f2c4f0e0202b70785b7946e992e58a59ac52dea6774d4f03b55545243cf1a12834e3f249a78d395e0d18f4d766004f1a2674802a747eaa901c3f10cda5500cb9122faa9f1df66c392079a1b40f0de1c6054196a11cbea40afb6ef5253cd6818f6625efce3b6def6ba7e4b37a40f7732e093daa7d52190935b8da58976ff3312ae50b187c1433c0f028edcc4c2838b6a9bfc226ca4b4530e7a4ccee1bfa2a3d396ae5a3fb512384b2fdd851f784a65e03f2c4fbe11a53c7777c023462239dd6f7521a3f6c7d5dd3ec9b3f233773d4b46d23cc375eb198c63301c21801f6520bcfb7966fc49b393f0061d974a2706df8c4a9449f11d7f3d2dcbb90c6b877045636e7c0c0fe4eb0f697545460c806910d2c355f1d253bc9d2452aaa549e27a1fac7cf4ed77f322e8fa894b6a83810a34b361901751a6f5eb65a0326e07de7c1216ccce2d0193f958bb3850a833f7ae432b65bc5a53975c155aa4bcb4f7b2c4e54df16efaf6ddea94e2c50b4cd1dfe06017e0e9d02900cffe1935e0491d77ffb4fdf85290fdd893d577b1131a610ef6a5c32b2ee0293617a37cbb08b847741c3b8017c25ca9052ca1079d8b78aebd47876d330a30f6a8c6d61dd1ab5589329de714d19d61370f8149748c72f132f0fc99f34d766c6938597040d8f9e2bb522ff99c63a344d6a2ae8aa8e51b7b90a4a806105fcbca31506c446151adfeceb51b91abfe43960977c87471cf9ad4074d30e10d6a7f03c63bd5d4317f68ff325ba3bd80bf4dc8b52a0ba031758022eb025cdd770b44d6d6cf0670f4e990b22347a7db848265e3e5eb72dfe8299ad7481a408322cac55786e52f633b2fb6b614eaed18d703dd84045a274ae8bfa73379661388d6991fe39b0d93debb41700b41f90a15c4d526250235ddcd6776fc77bc97e7a417ebcb31600d01e57f32162a8560cacc7e27a096d37a1a86952ec71bd89a3e9a30a2a26162984d7740f81193e8238e61f6b5b984d4d3dfa033c1bb7e4f0037febf406d91c0dccf32acf423cfa1e7071010d3f270121b493ce85054ef58bada42310138fe081adb04e2bd901f2f13458b3d6758158197107c14ebb193230cd1157380aa79cae1374a7c1e5bbcb80ee23e06ebfde206bfb0fcbc0edc4ebec309661bdd908d532eb0c6adc38b7ca7331dce8dfce39ab71e7c32d318d136b6100671a1ae6a6600e3899f31f0eed19e3417d134b90c9058f8632c798d4490da4987307cba922d61c39805d072b589bd52fdf1e86215c2d54e6670e07383a27bbffb5addf47d66aa85a0c6f9f32e59d85a44dd5d3b22dc2be80919b490437ae4f36a0ae55edf1d0b5cb4e9a3ecabee93dfc6e38d209d0fa6536d27a5d6fbb17641cde27525d61093f1b28072d111b2b4ae5f89d5974ee12e5cf7d5da4d6a31123041f33e61407e76cffcdcfd7e19ba58cf4b536f4c4938ae79324dc402894b44faf8afbab35282ab659d13c93f70412e85cb199a37ddec600545473cfb5a05e08d0b209973b2172b4d21fb69745a262ccde96ba18b2faa745b6fe189cf772a9f84cbfc";

    fn ipv4_udp(datagram: &[u8], dst_port: u16) -> Vec<u8> {
        let total = 20 + 8 + datagram.len();
        let mut packet = vec![0u8; total];
        packet[0] = 0x45;
        packet[2..4].copy_from_slice(&(total as u16).to_be_bytes());
        packet[8] = 64;
        packet[9] = 17;
        packet[12..16].copy_from_slice(&[10, 66, 67, 2]);
        packet[16..20].copy_from_slice(&[203, 0, 113, 1]);
        packet[20..22].copy_from_slice(&50000u16.to_be_bytes());
        packet[22..24].copy_from_slice(&dst_port.to_be_bytes());
        packet[24..26].copy_from_slice(&((8 + datagram.len()) as u16).to_be_bytes());
        packet[28..].copy_from_slice(datagram);
        packet
    }

    #[test]
    fn rfc9001_v1_initial_yields_sni() {
        let datagram = rfc9001_client_initial();
        let packet = ipv4_udp(&datagram, 443);
        let (sni, dst) = sni_from_ip_packet(&packet).expect("SNI из RFC 9001");
        assert_eq!(sni, "example.com");
        assert_eq!(dst, "203.0.113.1".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn rfc9369_v2_initial_yields_sni() {
        let datagram = hex::decode(RFC9369_V2_INITIAL).unwrap();
        let packet = ipv4_udp(&datagram, 443);
        let (sni, _) = sni_from_ip_packet(&packet).expect("SNI из RFC 9369");
        assert_eq!(sni, "example.com");
    }

    #[test]
    fn non_quic_port_is_ignored() {
        let datagram = rfc9001_client_initial();
        assert!(sni_from_ip_packet(&ipv4_udp(&datagram, 80)).is_none());
    }

    #[test]
    fn short_header_is_ignored() {
        let mut datagram = rfc9001_client_initial();
        datagram[0] &= 0x7f;
        assert!(sni_from_ip_packet(&ipv4_udp(&datagram, 443)).is_none());
    }

    #[test]
    fn unknown_version_is_ignored() {
        let mut datagram = rfc9001_client_initial();
        datagram[1..5].copy_from_slice(&0xdead_beefu32.to_be_bytes());
        assert!(sni_from_ip_packet(&ipv4_udp(&datagram, 443)).is_none());
    }

    #[test]
    fn crafted_vk_initial_yields_sni() {
        // Собрано тем же кодом, что и RFC-вектор: ClientHello с SNI vk.com.
        let datagram = hex::decode("c6000000010801020304050607080000449b201dc8c95ddb05bb6aece8e17c7c434b25c7a280cc0efe100bf8312232e45c005d5b42066060b602aacecec70348ea2db19bb37218ed8d87407ef5f9ca90724aae13f6a58056778a59cd01a68e7ecabcd50191b3a6ffa6c941ef196f685c1f02072add7fd08bc5bba50dcba1935cc9628abbf47ee8f181d5d2973f3f538086719a7cfa432bf84b4d7016808533f49e235d867aaefa3854accb7fd7ec1bf9fd542a9a8adcaa6e8d61a1c83caac3bc71af71f9db7eb08b0a78db345217b0a3da1a0362390387116e6cb6449458236d139126414a97ccbb0d4bc64c60a62075470fe2cc6367765e3c80892da073af74fb266bba470ec3232fd5a4d5af5c8bd6b851f6784244fbc66b01e73b24196f26eadbea42494ba2c18ad40c70588ef91414cb21e91d8dd7787199e282c5c1cbe3de263c9cbae5c044cf22d2a45c8f794d371fd507fe77256a05e17abcb322ea01bac1b4c01921a103c9aa6db1681d6a64226ff8b5990f43a762ab135d8f2959fd9b4336b712b53e9d2a11097328c8d6d5e4f93d7d8f4f62d80d8d540bbededaa4db98c45c81f3f1e1f223bf11771572b5a51883d59f211a49a6b861a87991b4f0b9411deb386dfffaaebad0a0f61617518ecfd072f83dbe9f9d1230b0e1c1df3c3bd384c8212b20eeeb76baf875c66f9868649b7b734ab0c6be8dc816601565015d247d4a85877d09af8eac23228366cf4e7a08ef1d201b6f0cc1996ecb469c366795d3faf676dbd8b1a45deeca19d13fa557a39415ac4bd0d016e374ccd49673c2354dd776713e4fba3e750eab1eb343201c1f370b530278c2b7fbc220aad709a00bbfde7a65b3a96ee5d230118b1cc3ae34a1331bbc538019622f41a6c93e10d8c6ca45e3f17e0cfa6ffb84b55fcae2e0b23d1018473fbc6a533ed0e160ed47010da090721fcfa961edc618fd5ec8a43c2e9ae855ac76972d37f03fbd4d019f268cf26b53288ddf5968205384b9022c8f06f771fa7b5b6abdeb10f46d186ff88427c2d082b9311a2bbd89083fb327a21f56d4c8031d512bb60998211f81e33980bdb52999d6d5c50f234969f39f3be01d4b2d7055acfc10f1e851b33653a4612f7ddaed7010ee0607f090811dde0440708c8a56375e2bb2391fab233a0d68eccc75fbb2d366a0a50f32ede3cb527431a035d56f0e3f85fa8f3b24ea4899e509c8a93051acf64a6634de494680fa073081d40d3a3ae9504c132c94cfc81ad3837c1a9217f754dc350c78c9afc656136ff11ca38b5b79aec5589af5b6ce9532949a756ecc4e15ceefcb3e7cdcf0b48ec362c39b955991dc922219ab49935869d8f5eefc8adc1e39ad2681faa889e24202b7066d9b07dd20b8d016e9d2570c826971d552c01d36b5505d65bb81a26c5763ce995b585ab509f4e12602236bb07cadaf11e68c0f2283172d4fa26f4dd757e4ad0539f1b99acc6437f5fc312cc1243a61cbf2ee9f75a4da8286ac3724e7243d76134ebef025ef800d5d331599d877a0933327eed94bb5640eae4644a55c983d3abb23beb41551a5bc6ada76dbf0a0a3b47c639986f48d8a36330a8e69539ce6cc0f6fa78960a9b9286a01835f43b90bbba5725c4e81c60485e19edfe82c63d40cb11401a41c3da3f85335fdd8558582064fcd8d8a1343cb3c104013f4").unwrap();
        let packet = ipv4_udp(&datagram, 443);
        let (sni, _) = sni_from_ip_packet(&packet).expect("SNI из собранного Initial");
        assert_eq!(sni, "vk.com");
    }

    const SPLIT_FIRST: &str = "c0000000010811121314151617180000449ed69e8769a8dbb75735559e393668691bcc0b26d1b9b7fc04d09d1de553318f802612b3cba5a39514ad2a70bda8dc2b569d892cc7c21bcd04090c7e3a2a947bc3cf5cd9ae826f83360a5b09467e08026c07fc41d9207c1827405837253113db93e5fe2a0aefafbec63d4216008a652c6b3d4a2e7a176caff5b1dcdd440f6cea689fe439ce8238789c3dfd7f88ee6e812f80439f7cadd909d45ee91973214464848e4865422c168bbc9c4ab003fecf3653e481f02ecb08c51faf18c2846098ec4a010e0a6ed9abd41d1fae369e9d7072bb003f49fa9b3170e3f42bcc95e881b6a915ea0500836000d58137be7478cfa28501b790f69b1b72678ba91ad62c4ef5ef2ca5d6405b727c4d000ed68c8b4e1eaff92f697dd7ccbfe8919b52bcc7ed7e7c57357e62a27fb7c6b4b9acf8e658e246475587dc3a11d221df0cd8c14b5e853c71e89dc8159df25c3ac8fd2c3ae8de3bbcd8af306b7c607b053baaf5b7381d2c4f49fccaa55990c7ca25a123082fc4cd598f51bb728d899c93993590a59ef4b69cb79dee29dc0ac4f7d6d2c91b6c6e86823f11c2846d6dbc9e433ff0da7553f0b756a9a548b5c7265c010139b65a77f5eb3c887e95b081294b4dcfafc1d2fbd0fa5d4af7ffc6876470cc006857588e3f6121bc736b8628aa9f3ad98634edd13dda1d5e493e63bafca602ce70fc962bebfbbec21b811c24c74be528f5cc312127b325b5f3505b2888c6daa4e18a866f3bd4793e2ff43b00a0232c10cfbc5ba3b09c7e3c18c71c09f303371e113ec1b211e9c790f7cb4fedb060ca1439979f41e1e54ab43c5546ad62c793623144d6196f929e6da3fa8885022bd853606ad35460a2a26601097d59f22a6374107e0310c67d9a1c3657eb26ed2852fb2990ac58fd29864c35b2f623d68e4ce5117a2e62a2f7a63a8feeb3a258ba3448ff6a7fbdaa090916e889a117f9f1e165a7e065c1c4672448a8eafde5d33b173a498bf5b765573f9485a2dc3ac85c5bb02ba5fc5210786b6817d9abe7f0a2ab85759bd87021d17cedb9abe4ca2e17ecd57d28404f3aa403da756c362be16fbe91805a8a8144a0199175f91774d42e099574c1a71c6a8c1b2b13698f0d4c5edcce4b19a60bd99e7a202f13debae2939cd9ad36ce98458eb2a5e7e0fd47128e1f498003ed9960211c26213febb28f2817063162cb44d730fe54666f7eab7f6693e8b15560635ac1fe8fe2bf0fa59dbc95eb373b6f756860cb0e10f5b7231eb6808f1af690c8cbd9217b181339e42434f0aa683c7923cca29b3cefd26396b714f32662b7ff56497b655f67450101d76448bc39bb72dff18dc5fda30e12b7f4f942dca9fe9fe8b7880a299ab035da14fc1a6f99abc57190a4c41785ff6d7d3cc74a64b2d92a31b61cea348fe6e4f9e386c49e89e7adfe9b9a4e429ab3b0bdf5135ee987e872e4d19dc51aadce3a0e2e06dcd32796767fda09e700bb23fe43da4374deacd70e670025e5433b50bc271b3676ceb12a88dd015a18466eebb8993fd3228cea12ce4c1c648b7ccd2df1be20b24e53d9d11372513632f821fefe1ddd06f49abaefdcd0e9891f4efc8ea219db02de7f3bc1463ff86da3dc777a5d4bc178c2cf7f08d4d058dbb671cb27ce428d97489886ec03352df7602029b75cb7c845a0bf0c0140";
    const SPLIT_SECOND: &str = "c8000000010811121314151617180000449ea56fc6fbc98be5c533f1574ecc150fae03cb9827c8a2521a0798ad2d120a5a185c09e3fa2c649d9f62a407bcac4bbc7906e1da11e0948dac11cecc15ce4d8750bac429752b082a8be9957235875b8dbc484d669ad5ba1f23ab769ea3ac2e6de2e3e9355346ed77ce385207447ae6f27b114e04501ccc964192a4e8b7a486b82b78fd2e01e1d520d6f4f8d3f6e8c9c73e7b28bc0be2576cede8a0e029cd1382c607c454868147c0db7c4be00ae64ca3c32f91b1d44add69b181e235cbfb098272505f2567da61c4db47dad33252bd54fd46e9c7692f74c63ec5bafe8d0ccff65dc51d3243e42b1954d2e6892c0100cde4616679f8385cde45c60a17163e938c555139a913d87ae714f12958dc64dba18242641aab3123285d039ff7be01d08a8d18cb3ed07aec176a1d608d2f7c23888045fffce5aa1e5c02caa1198c310d334e4b056792b73ba4aef1d23ea6e7c29acfe94132a438bd5d15534bdabaf46d6f9f05ed2d8c71da253c4a9ae5588e756fb73fc65d3ba3fcbb52b3f89f55034c3f9038cc36f3e13b5e712804b3be6f17680d5b2236fa6c956f0dfe2857ae3ad248dc5ce324a74fa2ceee5974dde4f95de42ea7c688354c1bd0508d1450771d9b04ba139163c653e3127bd9bc90644cbcd95a0ddf2271bf983bdd3474646bc6de7580db292a746de7224dc60a792b6d93d0df050aaeeeec8623e96d2c55afd93b066cd77f1006f7b193221a746577b1ad900968879cf86dde44f0304d8e9628cc71bfe556279edd9bbac6c4f54551ddea52e3f73600b902a27e65f6a5368c9ba114cd6ca367c92ff8ceb530de98fb985aa86a7ae0d58964262f72922339c46c2f1300468ae9e38aa5a7662f38afa1ca9cac052ef2a61e9b9a15492367341a069f66029ba63d78f535d01af90d9da741e6f6ee11aec0ebcb68d8bb71b55ef69740324ec1f1dde56d622b793987fa958e7da95cb5b8b0f462d0385a405afa781e27d32493742a0c140f62164951a88a89334eed154101dc425854b9ccfed871c33e894ca83028977f7ec849cdfc7cda0ea09a2bfc94c71c6757fea14e2c1e9df7b2e6df4b51f27448eb62cdffebc0baaa83751a294e8a89ed1b1ab5756722e48e04119eeca304fc228dbe0050e25f02a42b9af15f5038d632e2f4bcdd11e340cf60aea52bbc0591e65871111bb57e401194d29d7724c773b86463404de7cf68c68d57879ed2096cdf98799d03fbe26d762e1ba970ac53408e54953979a08e232d6fdc842b45bd61755de3c7c57b98bd13860ee7b917985c7b74faf5f4042e08ca9e9d0ad6589958e6900c5b42590c6002294c4e81559fda9496c3c7f4cbc4494b2642a8380140f4debf9775cd079a667ba6fab9d197ab0cd59a55a41f8c8b39955b39c2947d5dec894dea27bced55a503475d3d9e4722d219f3abea72b72c6d0c73a697c1acb254e954dd57cc3db1c7c219aa4df69225b43e939af4a9977ef85e736d903432d724c5812942869887217318e1638d2f116ae4aa8154fdeab398283e2c890454f27bbcbf677d0097ca2747b67f30f44bc335405f0eeac55ce24dc6bb1a2d21ea91b86c4679cc834d0978198afe011974cdf3dd5496aeea5de70fffe6edfd6260c947f44f06c026fd177a5275d0487e5a4de4cefbb50c18f3bd4cdacb";
    const ECH_DECOY: &str = "cb000000010821222324252627280000449e04718c0df3569d44532bf3d8563cecdb78c2776db0bb2fde31044d140b9f228c08e322806851e45342b42d6e2766fc72aa2451d291140ca6bceaa0003344eca9ef7968ab9ae10f000ea0c42d25076079ce4ab1f982c00048a77c4fa23c88fc764d59bc32c2005d69f8b91f4ded081b1a2e2cc2ca3ed725fef45da9dbacf0296a678b3d0b625b49004f826dae567f56dca417157eec6ecf50c4dc0aec4627dfefcc1c53479954fb4abf8385e3ba5ac7c624061e65300b81852b839424e3c56cd4d148a994bc4485d71894cec8a1b7441e6db51b454b97b590b91e2f520a70585a2debb78b3d4e0937cfda22b9dd0426294b9165110e0763fb75444db6567412b5c05cc7d7049e8da7736d99bdc477fe2d7d332eeeac26947dc8bbd6879513a4196bdaea8c7b40df4483ac997ae168b44108caf70cafa0454cd8c798a9fc7d8ca6d0dc11f07e768d22dab7e6edbe209c592757415320a3da4102f919d92da3156ac188f004f07df89a715df589d9fd5afad5a317fa7a74a03d058e987176bba854928f96b58fe735c2366a61e176888ec52d926220cef28e027322cf62dfe236c76b6e6e14400bb0158f12ce757589c036bf94644b5d7ce775f1bb8aa5588bc0f796b6df7fcb85447332c276f4576bb4f1b5b3127ba5d19e19b1abb2f4d8e82b33baccd5987ab10837c4174af8ed2258a19d089b26937b24f107ede45cff4b35d6706dcf63ec68c34feda003076aee3992ddf78369a5a60f4016b13960ae15f965efcd5ada92d826651876bae842db50c6c53eb2bd48b1f3f9994e81791a6c67694454563c916c7d78ad1fe9bb348c38e4c451941667f4b42d7d0d3a935dd0cf3483244aba2de62aad74c0e29f1ba18759aa1b94c5162e972024ccac5ef7ee9e4a9cad7effbb632ff4da8cacfe9c993e947a6996fef27bab17c810f796365bc6ac758410158ba0d2ef2dc9fd3718e7e6df663e6c2eaa9601fa2046fe1ea6466d17b4899194ac38b1b03838ef945c3cb15071695d650319be411cca6089085aebc6f2449bcf8f2fa4f85126fb24aa194435c89bcf4b921ec389c7dcbd90a88b3cc420f6c7c243f9d18147da981fedc3039e83e8f3fce776945d15fec4e3e171cbda5f2dff0a306a8f4f012d9da9bd2beb91138d10d9cd8d6c4ef56a7204a1c512003bb272c6722b1abc6421149ca2eed577d75dc458c28a8d219e60b0892523a956ea9dbff38c4a28794dce161db215fcaa634ec7f6bd99d99f690265565788103ccbc53c2180af330322b0ec3e4cf2f693a8922a4e9d7df92b073672093a92962c6ffd8e91302e952639f26ce912c52b1b38d62dd41c846dbd49b3c30797855a624007895f449b0d543783220346f104da250573b434bb41a8522081932f1970158ed6ff219af8af8503d0ccb3800ee60c8954b78cffb074a05253bcc81757c08c92146f8e6382e5bf12d670b08427679959d7f4bda06710dfcf6cce898ba2d0024d0933efc7efee8ca87b56717e715a96261e78e76645f26e424a880cff8dd76870c37284e96af5389131717401b9f4caceb240b80101ffa72a79845f774f021bb15b35ffac36658b4c5bf9e09dfe83a70814c660cb91d838ed1dc40eab54ed7daca8fb56d0e9aefd223a65e57cde5eba98d683a8cadabbdf1de36ffdc7b1";

    #[test]
    fn split_client_hello_is_reassembled() {
        reset_caches();
        let first = ipv4_udp(&hex::decode(SPLIT_FIRST).unwrap(), 443);
        assert!(
            sni_from_ip_packet(&first).is_none(),
            "первый фрагмент не содержит полного ClientHello"
        );
        let second = ipv4_udp(&hex::decode(SPLIT_SECOND).unwrap(), 443);
        let (sni, _) = sni_from_ip_packet(&second).expect("SNI после сборки фрагментов");
        assert_eq!(sni, "vk.com");
    }

    #[test]
    fn duplicate_fragment_does_not_break_reassembly() {
        reset_caches();
        let first = ipv4_udp(&hex::decode(SPLIT_FIRST).unwrap(), 443);
        assert!(sni_from_ip_packet(&first).is_none());
        // Повтор первого фрагмента (ретрансмиссия) не должен ломать сборку.
        assert!(sni_from_ip_packet(&first).is_none());
        let second = ipv4_udp(&hex::decode(SPLIT_SECOND).unwrap(), 443);
        let (sni, _) = sni_from_ip_packet(&second).expect("SNI после дубля");
        assert_eq!(sni, "vk.com");
    }

    #[test]
    fn ech_decoy_is_not_published() {
        reset_caches();
        let packet = ipv4_udp(&hex::decode(ECH_DECOY).unwrap(), 443);
        assert!(
            sni_from_ip_packet(&packet).is_none(),
            "при ECH внешний SNI — обманка"
        );
    }

    #[test]
    fn truncated_datagram_is_ignored() {
        let datagram = rfc9001_client_initial();
        let cut = ipv4_udp(&datagram[..600], 443);
        assert!(sni_from_ip_packet(&cut).is_none());
    }
}
