use crate::model::{Room, Wall};

pub fn clamp(v: f64, lo: f64, hi: f64) -> f64 {
    if !v.is_finite() {
        return lo;
    }
    if v < lo {
        return lo;
    }
    if v > hi {
        return hi;
    }
    v
}

pub fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

pub fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

pub fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

pub fn dist(x1: f64, y1: f64, x2: f64, y2: f64) -> f64 {
    (x2 - x1).hypot(y2 - y1)
}

pub fn segments_intersect(
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    x3: f64,
    y3: f64,
    x4: f64,
    y4: f64,
) -> bool {
    let ccw = |ax: f64, ay: f64, bx: f64, by: f64, cx: f64, cy: f64| -> f64 {
        (bx - ax) * (cy - ay) - (by - ay) * (cx - ax)
    };
    let on_seg = |ax: f64, ay: f64, bx: f64, by: f64, px: f64, py: f64| -> bool {
        px >= ax.min(bx) - 1e-9
            && px <= ax.max(bx) + 1e-9
            && py >= ay.min(by) - 1e-9
            && py <= ay.max(by) + 1e-9
    };
    let d1 = ccw(x1, y1, x2, y2, x3, y3);
    let d2 = ccw(x1, y1, x2, y2, x4, y4);
    let d3 = ccw(x3, y3, x4, y4, x1, y1);
    let d4 = ccw(x3, y3, x4, y4, x2, y2);

    if ((d1 > 0.0 && d2 < 0.0) || (d1 < 0.0 && d2 > 0.0))
        && ((d3 > 0.0 && d4 < 0.0) || (d3 < 0.0 && d4 > 0.0))
    {
        return true;
    }
    const EPS: f64 = 1e-9;
    (d1.abs() <= EPS && on_seg(x1, y1, x2, y2, x3, y3))
        || (d2.abs() <= EPS && on_seg(x1, y1, x2, y2, x4, y4))
        || (d3.abs() <= EPS && on_seg(x3, y3, x4, y4, x1, y1))
        || (d4.abs() <= EPS && on_seg(x3, y3, x4, y4, x2, y2))
}

pub fn wall_attenuation_along_ray(x1: f64, y1: f64, x2: f64, y2: f64, walls: &[Wall]) -> f64 {
    let mut total = 0.0;
    for w in walls {
        if segments_intersect(x1, y1, x2, y2, w.x1, w.y1, w.x2, w.y2) {
            total += w.attenuation_db;
        }
    }
    total
}

pub fn fresnel_excess_path(ax: f64, ay: f64, bx: f64, by: f64, px: f64, py: f64) -> f64 {
    let d_ab = dist(ax, ay, bx, by);
    if d_ab < 1e-6 {
        return dist(ax, ay, px, py);
    }
    dist(ax, ay, px, py) + dist(px, py, bx, by) - d_ab
}

pub fn point_in_room(x: f64, y: f64, r: &Room) -> bool {
    x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h
}

pub fn find_room<'a>(x: f64, y: f64, rooms: &'a [Room]) -> Option<&'a Room> {
    rooms.iter().find(|r| point_in_room(x, y, r))
}

pub fn predict_rssi(tx_power_1m: f64, mut path_loss_exp: f64, mut distance_m: f64, wall_loss_db: f64) -> f64 {
    if distance_m < 0.35 {
        distance_m = 0.35;
    }
    if path_loss_exp <= 0.0 {
        path_loss_exp = 2.6;
    }
    let rssi = tx_power_1m - 10.0 * path_loss_exp * distance_m.log10() - wall_loss_db;
    clamp(rssi, -100.0, -15.0)
}

pub fn estimate_distance_m(rssi: f64, tx_power_1m: f64, mut path_loss_exp: f64) -> f64 {
    if path_loss_exp <= 0.0 {
        path_loss_exp = 2.6;
    }
    let exp = (tx_power_1m - rssi) / (10.0 * path_loss_exp);
    clamp(10.0_f64.powf(exp), 0.3, 45.0)
}

pub fn rssi_to_quality(rssi: f64) -> f64 {
    clamp((rssi + 95.0) / 60.0, 0.0, 1.0)
}

pub fn freq_mhz_to_channel(freq: i32) -> i32 {
    if freq == 2484 {
        14
    } else if (2412..=2472).contains(&freq) {
        (freq - 2407) / 5
    } else if (5005..=5895).contains(&freq) {
        (freq - 5000) / 5
    } else if freq == 5935 {
        2
    } else if (5955..=7115).contains(&freq) {
        (freq - 5950) / 5
    } else {
        0
    }
}

pub fn band_from_freq_channel(freq_mhz: i32, channel: i32) -> &'static str {
    if (5925..=7125).contains(&freq_mhz) {
        "6GHz"
    } else if (4900..5925).contains(&freq_mhz) {
        "5GHz"
    } else if (2400..3000).contains(&freq_mhz) {
        "2.4GHz"
    } else if channel > 177 && channel <= 233 {
        "6GHz"
    } else if channel > 14 {
        "5GHz"
    } else if channel > 0 {
        "2.4GHz"
    } else {
        "5GHz"
    }
}

pub fn is_24ghz_band(freq_mhz: i32, channel: i32) -> bool {
    (2400..3000).contains(&freq_mhz) || (freq_mhz == 0 && (1..=14).contains(&channel))
}

/// Applies continuous Friis wavelength reference adjustment at 1m relative to 5.18 GHz
/// (`20 * log10(5180 / freq_mhz)`) so 2.4 GHz, 5 GHz, and 6 GHz distance estimates stay
/// physically consistent across Wi-Fi 1 through Wi-Fi 8 bands.
pub fn band_tx_power_1m(default_tx: f64, freq_mhz: i32, channel: i32) -> f64 {
    if (2400..=7125).contains(&freq_mhz) {
        return default_tx - 20.0 * (freq_mhz as f64 / 5180.0).log10();
    }
    if channel > 177 && channel <= 233 {
        default_tx - 1.97
    } else if is_24ghz_band(freq_mhz, channel) {
        default_tx + 6.55
    } else {
        default_tx
    }
}
