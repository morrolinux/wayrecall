use wayrecall_video::{Decoder, Encoder, Rgb, Settings};

/// Something like a screen: flat areas, sharp edges, a little text-like
/// pattern that moves with `step`.
fn screen(width: u32, height: u32, step: u32) -> Rgb {
    let mut data = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            let p = if x < width / 4 {
                [40, 44, 52]
            } else if (y / 16) % 2 == 0 && ((x + step * 8) / 3) % 5 < 2 && x > width / 3 {
                [20, 20, 20]
            } else if y < 24 {
                [200, 60, 60]
            } else {
                [245, 245, 240]
            };
            data.extend_from_slice(&p);
        }
    }
    Rgb {
        data,
        width,
        height,
    }
}

fn psnr(a: &Rgb, b: &Rgb) -> f64 {
    let mut sum = 0f64;
    let stride_a = a.width as usize * 3;
    let stride_b = b.width as usize * 3;
    let (w, h) = (b.width as usize, b.height as usize);
    for y in 0..h {
        for x in 0..w * 3 {
            let d = f64::from(a.data[y * stride_a + x]) - f64::from(b.data[y * stride_b + x]);
            sum += d * d;
        }
    }
    let mse = sum / (w * h * 3) as f64;
    10.0 * (255.0 * 255.0 / mse.max(1e-9)).log10()
}

#[test]
fn pictures_come_back() {
    let (w, h) = (640, 360);
    let mut encoder = Encoder::new(w, h, Settings::default()).unwrap();
    let mut decoder = Decoder::new().unwrap();
    let mut packets = Vec::new();
    for step in 0..8 {
        let picture = screen(w, h, step);
        let packet = encoder.encode(&picture, step == 5).unwrap();
        assert_eq!(packet.key, step == 0 || step == 5, "step {step}");
        let back = decoder.decode(&packet.data).unwrap();
        assert_eq!((back.width, back.height), (w, h));
        let q = psnr(&picture, &back);
        assert!(q > 30.0, "step {step}: PSNR {q:.1}");
        packets.push(packet);
    }
    // Nothing changed much: the others are far smaller than the first.
    assert!(packets[1].data.len() * 4 < packets[0].data.len());

    // A key packet in the middle is enough by itself, with what follows.
    let mut fresh = Decoder::new().unwrap();
    for (step, packet) in packets.iter().enumerate().skip(5) {
        let back = fresh.decode(&packet.data).unwrap();
        assert!(psnr(&screen(w, h, step as u32), &back) > 30.0);
    }
}

#[test]
fn a_packet_without_its_key_is_refused_or_wrong_not_a_crash() {
    let (w, h) = (256, 128);
    let mut encoder = Encoder::new(w, h, Settings::default()).unwrap();
    let _ = encoder.encode(&screen(w, h, 0), false).unwrap();
    let second = encoder.encode(&screen(w, h, 1), false).unwrap();
    let mut decoder = Decoder::new().unwrap();
    let _ = decoder.decode(&second.data);
    assert!(decoder.decode(b"not av1 at all").is_err());
}

#[test]
fn odd_sides_lose_a_line() {
    let (w, h) = (301, 201);
    let mut encoder = Encoder::new(w, h, Settings::default()).unwrap();
    assert_eq!(encoder.size(), (300, 200));
    let packet = encoder.encode(&screen(w, h, 0), false).unwrap();
    let back = Decoder::new().unwrap().decode(&packet.data).unwrap();
    assert_eq!((back.width, back.height), (300, 200));
}

#[test]
fn tiny_screens_and_other_sizes_are_refused() {
    assert!(Encoder::new(32, 600, Settings::default()).is_err());
    let mut encoder = Encoder::new(320, 240, Settings::default()).unwrap();
    assert!(encoder.encode(&screen(640, 480, 0), false).is_err());
}
