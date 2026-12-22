//! The frozen protocol vectors (protocol/vectors/*.json). Each layer ported to Rust adds its file
//! here; `cargo test` must pass all of them. The files are read with the crate's own JSON parser,
//! so strings keep their exact UTF-16 (lone surrogates included).

use meshdrop_core::canonical::{self, JVal};
use meshdrop_core::{identity, x509};
use ring::signature::{EcdsaKeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use std::path::PathBuf;

fn vectors() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../protocol/vectors")
}

fn load(name: &str) -> JVal {
    canonical::parse(&std::fs::read_to_string(vectors().join(name)).unwrap()).unwrap()
}

fn get<'a>(v: &'a JVal, k: &str) -> &'a JVal {
    let JVal::Obj(m) = v else { panic!("not an object looking up {k}") };
    let key: Vec<u16> = k.encode_utf16().collect();
    &m.iter().find(|(mk, _)| *mk == key).unwrap_or_else(|| panic!("missing {k}")).1
}

fn text(v: &JVal) -> String {
    let JVal::Str(s) = v else { panic!("not a string") };
    String::from_utf16(s).expect("vector string is well-formed")
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

#[test]
fn canonical_v1_cases() {
    let v = load("canonical-v1.json");
    let JVal::Arr(cases) = get(&v, "cases") else { panic!() };
    assert!(cases.len() >= 10);
    for c in cases {
        let name = text(get(c, "name"));
        let got = canonical::canonical(get(c, "input")).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(got, text(get(c, "canonical")), "case {name}");
        assert_eq!(identity::hex(got.as_bytes()), text(get(c, "canonicalHex")), "case {name} bytes");
    }
}

#[test]
fn canonical_v1_signing() {
    let all = load("canonical-v1.json");
    let s = get(&all, "signing");
    let domain = text(get(s, "domain"));
    let payload = canonical::canonical(get(s, "payloadValue")).unwrap();
    assert_eq!(payload, text(get(s, "payload")));
    let mut msg = domain.as_bytes().to_vec();
    msg.push(0);
    msg.extend_from_slice(payload.as_bytes());
    assert_eq!(identity::hex(&msg), text(get(s, "signedMessageHex")));

    let spki = unhex(&text(get(s, "spkiDerHex")));
    assert_eq!(identity::sha256_hex(&spki), text(get(s, "spkiSha256Hex")));
    let point = x509::spki_point(&spki).unwrap();
    assert_eq!(x509::spki_der(&point), spki, "SPKI round trip");
    // ECDSA is randomised: the stored signature verifies, and a fresh one does too
    assert!(canonical::verify_domain(&domain, payload.as_bytes(), &text(get(s, "signatureB64")), &point));
    assert!(!canonical::verify_domain("meshdrop/v1/other", payload.as_bytes(), &text(get(s, "signatureB64")), &point));
    let key = EcdsaKeyPair::from_private_key_and_public_key(
        &ECDSA_P256_SHA256_ASN1_SIGNING,
        &unhex(&text(get(s, "privateKeyScalarHex"))),
        &point,
        &ring::rand::SystemRandom::new(),
    )
    .unwrap();
    let sig = canonical::sign_domain(&domain, payload.as_bytes(), &key).unwrap();
    assert!(canonical::verify_domain(&domain, payload.as_bytes(), &sig, &point));
}

#[test]
fn x509_v1_tbs() {
    let v = load("x509-v1.json");
    let pkcs8 = identity::pem_decode("PRIVATE KEY", &text(get(&v, "privateKeyPem"))).unwrap();
    let key = identity::key_from_pkcs8(&pkcs8).unwrap();
    let spki = x509::spki_der(canonical::public_point(&key));
    assert_eq!(identity::hex(&spki), text(get(&v, "publicKeySpkiHex")));
    let tbs = x509::tbs(&spki, &unhex(&text(get(&v, "serialHex"))), &text(get(&v, "commonName")));
    assert_eq!(identity::hex(&tbs), text(get(&v, "tbsHex")));
    // a whole certificate from the same parts parses back and verifies under the key
    let cert = x509::self_signed(&key, &unhex(&text(get(&v, "serialHex"))), &text(get(&v, "commonName"))).unwrap();
    let (t, s, _) = x509::parse_cert(&cert).unwrap();
    assert_eq!(t, &tbs[..]);
    assert_eq!(s, &spki[..]);
    assert!(x509::verify_cert(&cert, canonical::public_point(&key)));
}

#[test]
fn identity_create_and_reload() {
    let dir = std::env::temp_dir().join(format!("md-core-rs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let a = identity::load_or_create(&dir).unwrap();
    let b = identity::load_or_create(&dir).unwrap();
    assert_eq!(a.device_id, b.device_id);
    assert_eq!(a.device_id, identity::device_id_of(&a.cert_der));
    std::fs::remove_file(dir.join("identity/cert.der")).unwrap();
    let e = identity::load_or_create(&dir).err().unwrap().to_string();
    assert!(e.contains("cert.der is missing"), "{e}");
    std::fs::remove_dir_all(&dir).unwrap();
}

fn json_file(name: &str) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(vectors().join(name)).unwrap()).unwrap()
}

fn hx(v: &serde_json::Value, k: &str) -> Vec<u8> {
    unhex(v[k].as_str().unwrap_or_else(|| panic!("missing {k}")))
}

#[test]
fn hpke_auth_p256_rfc9180() {
    use meshdrop_core::hpke::{self, Aead};
    let all = json_file("hpke-auth-p256.json");
    for c in all.as_array().unwrap() {
        let aead = match c["aead_id"].as_u64().unwrap() {
            1 => Aead::Aes128Gcm,
            2 => Aead::Aes256Gcm,
            n => panic!("aead {n}"),
        };
        let sk_e = hpke::secret_from_scalar(&hx(c, "skEm")).unwrap();
        let sk_r = hpke::secret_from_scalar(&hx(c, "skRm")).unwrap();
        let sk_s = hpke::secret_from_scalar(&hx(c, "skSm")).unwrap();
        assert_eq!(hpke::point(&sk_r.public_key()), hx(c, "pkRm"));
        assert_eq!(hpke::point(&sk_s.public_key()), hx(c, "pkSm"));
        let info = hx(c, "info");
        let (enc, ctx, shared) = hpke::setup_auth_s(&sk_r.public_key(), &info, &sk_s, aead, Some(&sk_e));
        assert_eq!(enc, hx(c, "enc"));
        assert_eq!(shared, hx(c, "shared_secret"));
        assert_eq!(ctx.key, hx(c, "key"));
        assert_eq!(ctx.base_nonce.to_vec(), hx(c, "base_nonce"));
        assert_eq!(ctx.exporter_secret.to_vec(), hx(c, "exporter_secret"));
        let rctx = hpke::setup_auth_r(&enc, &sk_r, &info, &sk_s.public_key(), aead).unwrap();
        assert_eq!(rctx, ctx);
        for (seq, e) in c["encryptions"].as_array().unwrap().iter().enumerate() {
            assert_eq!(hpke::nonce_at(&ctx, seq as u128).unwrap().to_vec(), hx(e, "nonce"));
            let ct = hpke::seal_at(&ctx, seq as u128, &hx(e, "aad"), &hx(e, "pt")).unwrap();
            assert_eq!(ct, hx(e, "ct"), "seq {seq}");
            assert_eq!(hpke::open_at(&rctx, seq as u128, &hx(e, "aad"), &ct).unwrap(), hx(e, "pt"));
        }
        assert!(hpke::open_at(&rctx, 1, b"", &hpke::seal_at(&ctx, 0, b"", b"x").unwrap()).is_err());
    }
}

#[test]
fn chunk_v1() {
    use meshdrop_core::{chunk, hpke};
    let v = json_file("chunk-v1.json");
    let i = &v["inputs"];
    let sk_s = hpke::secret_from_scalar(&hx(i, "senderPrivateKeyScalarHex")).unwrap();
    let sk_r = hpke::secret_from_scalar(&hx(i, "receiverPrivateKeyScalarHex")).unwrap();
    let sk_e = hpke::secret_from_scalar(&hx(i, "skEScalarHex")).unwrap();
    // the manifest through the JS-semantics parser (strings keep their UTF-16)
    let jv = load("chunk-v1.json");
    let manifest = get(&jv, "manifest");
    let mj = chunk::serialize_manifest(manifest).unwrap();
    assert_eq!(mj, v["manifestJson"].as_str().unwrap());
    assert_eq!(mj.as_bytes(), hx(&v, "manifestJsonHex"));
    let sid = i["sessionId"].as_str().unwrap();
    assert_eq!(chunk::session_info(sid), hx(&v, "infoHex"));

    let from = i["fromDeviceId"].as_str().unwrap();
    let (offer, ctx) = chunk::create_offer(from, &sk_s, &sk_r.public_key(), manifest, Some(&sk_e)).unwrap();
    assert_eq!(ctx.key, hx(&v, "keyHex"));
    assert_eq!(ctx.base_nonce.to_vec(), hx(&v, "baseNonceHex"));
    assert_eq!(ctx.exporter_secret.to_vec(), hx(&v, "exporterSecretHex"));
    assert_eq!(offer, v["offer"]);
    assert_eq!(offer.to_string(), v["offer"].to_string(), "offer key order");

    let c = &v["chunk"];
    let (f, ix) = (c["fileId"].as_u64().unwrap() as u32, c["index"].as_u64().unwrap() as u32);
    assert_eq!(chunk::chunk_seq(f, ix), c["seq"].as_str().unwrap().parse::<u128>().unwrap());
    assert_eq!(chunk::chunk_aad(sid, f, ix), hx(c, "aadHex"));
    let sealed = chunk::seal_chunk(&ctx, sid, f, ix, &hx(c, "plaintextHex")).unwrap();
    assert_eq!(sealed, hx(c, "sealedHex"));

    // receiver side
    let (m2, rctx) = chunk::accept_offer(i["toDeviceId"].as_str().unwrap(), &sk_r, &sk_s.public_key(), &offer).unwrap();
    assert_eq!(chunk::serialize_manifest(&m2).unwrap(), mj);
    assert_eq!(chunk::open_chunk(&rctx, sid, f, ix, &sealed).unwrap(), hx(c, "plaintextHex"));
    assert!(chunk::open_chunk(&rctx, sid, f, ix + 1, &sealed).is_err());
    assert_eq!(chunk::import_ctx(&chunk::export_ctx(&ctx)).unwrap(), ctx);
}

fn ring_key(scalar: &[u8]) -> (EcdsaKeyPair, Vec<u8>) {
    use meshdrop_core::hpke;
    let point = hpke::point(&hpke::secret_from_scalar(scalar).unwrap().public_key());
    let k = EcdsaKeyPair::from_private_key_and_public_key(&ECDSA_P256_SHA256_ASN1_SIGNING, scalar, &point, &ring::rand::SystemRandom::new()).unwrap();
    (k, point)
}

#[test]
fn membership_v1() {
    use meshdrop_core::mesh;
    let jv = load("membership-v1.json");
    let v = json_file("membership-v1.json");
    let (root, point) = ring_key(&hx(&v, "rootPrivateKeyScalarHex"));
    assert_eq!(x509::spki_der(&point), hx(&v, "rootSpkiDerHex"));
    let list = mesh::validate_list(get(&jv, "list")).unwrap();
    let canon = canonical::canonical(&list).unwrap();
    assert_eq!(canon, v["canonical"].as_str().unwrap());
    let signed = JVal::Obj(vec![("list".encode_utf16().collect(), get(&jv, "list").clone()), ("sig".encode_utf16().collect(), get(&jv, "signatureB64").clone())]);
    assert_eq!(mesh::verify_signed(&signed, &point).unwrap(), list);
    let fresh = mesh::sign_list(get(&jv, "list"), &root).unwrap();
    assert_eq!(mesh::verify_signed(&fresh, &point).unwrap(), list);
    // a changed list fails the signature; a wrong anchor fails too
    let JVal::Obj(mut lo) = list.clone() else { panic!() };
    lo.iter_mut().find(|(k, _)| String::from_utf16_lossy(k) == "version").unwrap().1 = JVal::Num(99.0);
    let forged = JVal::Obj(vec![("list".encode_utf16().collect(), JVal::Obj(lo)), ("sig".encode_utf16().collect(), get(&jv, "signatureB64").clone())]);
    assert_eq!(mesh::verify_signed(&forged, &point).unwrap_err().to_string(), "bad signature");
}

#[test]
fn envelope_v1() {
    use meshdrop_core::mesh;
    let jv = load("envelope-v1.json");
    let v = json_file("envelope-v1.json");
    let (key, point) = ring_key(&hx(&v, "senderScalarHex"));
    assert_eq!(x509::spki_der(&point), hx(&v, "senderSpkiDerHex"));
    let unsigned = get(&jv, "unsignedHeader");
    assert_eq!(canonical::canonical(unsigned).unwrap(), v["unsignedHeaderCanonical"].as_str().unwrap());
    let body = hx(&v, "bodyHex");
    let header = get(&jv, "header");
    let pubs = |id: &str| (id == "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").then(|| point.clone());
    mesh::open_envelope(header, &body, pubs).unwrap();
    assert_eq!(mesh::encode_frame(header, &body).unwrap(), hx(&v, "frameHex"));
    let frame = hx(&v, "frameHex");
    let (h2, b2) = mesh::decode_frame(&frame).unwrap();
    assert_eq!(canonical::canonical(&h2).unwrap(), canonical::canonical(header).unwrap());
    assert_eq!(b2, &body[..]);
    let sealed = mesh::seal_envelope(unsigned, &body, &key).unwrap();
    mesh::open_envelope(&sealed, &body, pubs).unwrap();
    assert_eq!(mesh::open_envelope(&sealed, b"other", pubs).unwrap_err().to_string(), "invalid envelope: body hash mismatch");
}

#[test]
fn invite_and_pair_v1() {
    use meshdrop_core::mesh::{self, Addr};
    let v = json_file("invite-v1.json");
    let i = &v["invite"];
    let inv = mesh::parse_invite_uri(v["uri"].as_str().unwrap()).unwrap();
    assert_eq!(inv.secret, hx(i, "secretHex"));
    assert_eq!(inv.inviter, i["inviter"].as_str().unwrap());
    assert_eq!(inv.mesh, i["mesh"].as_str().unwrap());
    assert_eq!(inv.lan, vec![Addr { host: "192.168.1.20".into(), port: 53318 }]);
    assert_eq!(inv.hub_urls, vec![i["hubUrls"][0].as_str().unwrap().to_string()]);
    assert_eq!(inv.expires_at, i["expiresAt"].as_u64().unwrap());
    assert_eq!(mesh::invite_uri(&inv), v["uri"].as_str().unwrap());
    assert_eq!(mesh::join_proof(&inv.secret, v["newDeviceId"].as_str().unwrap(), &inv.inviter), v["proofB64"].as_str().unwrap());

    let v = json_file("pair-v1.json");
    let l = &v["link"];
    let p = mesh::parse_pair_link_uri(v["uri"].as_str().unwrap()).unwrap();
    assert_eq!(p.secret, hx(l, "secretHex"));
    assert_eq!(p.owner, l["owner"].as_str().unwrap());
    assert_eq!(p.alias, l["alias"].as_str().unwrap());
    assert_eq!(p.lan.iter().map(|a| if a.host.contains(':') { format!("[{}]:{}", a.host, a.port) } else { format!("{}:{}", a.host, a.port) }).collect::<Vec<_>>(), vec!["192.168.1.5:53317", "[fe80::1]:53317"]);
    assert_eq!(p.expires_at, l["expiresAt"].as_u64().unwrap());
    assert_eq!(mesh::pair_link_uri(&p), v["uri"].as_str().unwrap());
    assert_eq!(mesh::pair_proof(&p.secret, v["phone"].as_str().unwrap(), &p.owner), v["proof"].as_str().unwrap());
}

#[test]
fn recovery_v1() {
    use meshdrop_core::recovery::{self, Kdf};
    let jv = load("recovery-v1.json");
    let v = json_file("recovery-v1.json");
    let pem = v["rootKeyPem"].as_str().unwrap();
    let file = recovery::export(
        pem,
        get(&jv, "membership"),
        v["passphraseNfd"].as_str().unwrap(),
        Some((Kdf { n: 131072.0, r: 8.0, p: 1.0 }, hx(&v, "saltHex").try_into().unwrap(), hx(&v, "nonceHex").try_into().unwrap())),
    )
    .unwrap();
    assert_eq!(file, v["file"].as_str().unwrap());
    for pass in ["passphraseNfc", "passphraseNfd"] {
        let (got_pem, m) = recovery::import(&file, v["passphraseNfc"].as_str().unwrap(), false).unwrap();
        assert_eq!(got_pem, pem, "{pass}");
        assert_eq!(canonical::canonical(&m).unwrap(), canonical::canonical(get(&jv, "membership")).unwrap());
    }
    assert_eq!(recovery::import(&file, "wrong passphrase!!", false).unwrap_err().to_string(), "bad-passphrase-or-corrupt");
    let weak = file.replace("\"N\":131072", "\"N\":1024");
    assert_eq!(recovery::import(&weak, "x", false).unwrap_err().to_string(), "bad-kdf-params");
}

#[test]
fn link_v1() {
    use meshdrop_core::lanes;
    let jv = load("link-v1.json");
    let v = json_file("link-v1.json");
    let key = hx(&v, "keyHex");
    let id = v["linkId"].as_str().unwrap();
    let c = &v["chunk"];
    let (f, i, last) = (c["fileIdx"].as_u64().unwrap() as u32, c["chunkIdx"].as_u64().unwrap(), c["last"].as_bool().unwrap());
    let sealed = lanes::link_seal_chunk(&key, id, f, i, last, &hx(c, "plainHex")).unwrap();
    assert_eq!(sealed, hx(c, "sealedHex"));
    assert_eq!(lanes::link_open_chunk(&key, id, f, i, last, &sealed).unwrap(), hx(c, "plainHex"));
    assert!(lanes::link_open_chunk(&key, id, f, i, !last, &sealed).is_err());
    let m = get(get(&jv, "manifest"), "value");
    let sm = lanes::link_seal_manifest(&key, id, m).unwrap();
    assert_eq!(sm, hx(&v["manifest"], "sealedHex"));
    assert_eq!(&lanes::link_open_manifest(&key, id, &sm).unwrap(), m);
}

#[test]
fn kvm_lane() {
    use meshdrop_core::lanes;
    let v = json_file("kvm-lane.json");
    let key = unhex(v["key"].as_str().unwrap());
    for p in v["packets"].as_array().unwrap() {
        let (dir, ty) = (p["dir"].as_u64().unwrap() as u8, p["type"].as_u64().unwrap() as u8);
        let seq: u64 = p["seq"].as_str().unwrap().parse().unwrap();
        let body = unhex(p["body"].as_str().unwrap());
        let pkt = lanes::lane_seal(&key, dir, ty, seq, &body).unwrap();
        assert_eq!(pkt, unhex(p["packet"].as_str().unwrap()));
        assert_eq!(lanes::lane_open(&key, dir, &pkt), Some((ty, seq, body)));
        assert_eq!(lanes::lane_open(&key, 3 - dir, &pkt), None);
    }
}

#[test]
fn btmux_v1() {
    use meshdrop_core::lanes::{self, BtReader};
    let v = json_file("btmux-v1.json");
    let frames = v["frames"].as_array().unwrap();
    let mut want = Vec::new();
    for f in frames {
        let (ty, stream, payload) = (f["type"].as_u64().unwrap() as u8, f["stream"].as_u64().unwrap() as u32, hx(f, "payloadHex"));
        assert_eq!(lanes::bt_encode(ty, stream, &payload).unwrap(), hx(f, "frameHex"), "{}", f["name"]);
        want.push(lanes::BtFrame { ty, stream, payload });
    }
    let all = hx(&v, "concatHex");
    for split in [1usize, 2, 5, 9, 13, 64, all.len()] {
        let mut r = BtReader::default();
        let got: Vec<_> = all.chunks(split).flat_map(|c| r.push(c).unwrap()).collect();
        assert_eq!(got, want, "split {split}");
    }
    for bad in v["invalid"].as_array().unwrap() {
        assert!(BtReader::default().push(&hx(bad, "frameHex")).is_err(), "{}", bad["name"]);
    }
}

