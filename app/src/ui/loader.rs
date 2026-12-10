use std::fmt::Write;

type Point = [f32; 2];
type Segment = [Point; 4];

const STEPS: usize = 32;

const LOGO: [Segment; 10] = [
    [[96.7902, 24.4236], [95.8002, 55.7136], [73.3802, 81.3336], [57.3602, 78.1336]],
    [[57.3602, 78.1336], [42.5802, 75.4236], [35.9302, 56.9436], [49.7302, 50.7836]],
    [[49.7302, 50.7836], [63.7702, 43.6336], [76.5802, 69.2636], [109.3502, 76.9036]],
    [[109.3502, 76.9036], [148.2902, 86.7536], [195.5902, 71.4836], [208.9002, 40.1836]],
    [[208.9002, 40.1836], [221.9602, 9.3836], [202.9902, -8.1064], [184.5102, 3.7236]],
    [[184.5102, 3.7236], [152.9702, 18.9936], [126.1102, 72.7136], [97.0302, 116.0835]],
    [[97.0302, 116.0835], [70.4202, 155.5035], [43.3202, 174.4736], [21.3902, 168.3136]],
    [[21.3902, 168.3136], [-2.7598, 161.9136], [-6.6998, 140.2236], [10.7902, 122.4836]],
    [[10.7902, 122.4836], [32.2302, 98.8336], [65.4902, 106.2235], [98.2702, 116.0835]],
    [[98.2702, 116.0835], [140.4002, 128.6435], [185.7402, 138.0135], [213.0902, 125.4436]],
];

fn lerp(a: Point, b: Point, t: f32) -> Point {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

fn split(segment: &Segment, t: f32) -> Segment {
    let [p0, p1, p2, p3] = *segment;
    let (a, b, c) = (lerp(p0, p1, t), lerp(p1, p2, t), lerp(p2, p3, t));
    let (d, e) = (lerp(a, b, t), lerp(b, c, t));
    [p0, a, d, lerp(d, e, t)]
}

fn table(segment: &Segment) -> [f32; STEPS + 1] {
    let mut lengths = [0.0; STEPS + 1];
    let mut last = segment[0];
    for i in 1..=STEPS {
        let point = split(segment, i as f32 / STEPS as f32)[3];
        lengths[i] = lengths[i - 1] + (point[0] - last[0]).hypot(point[1] - last[1]);
        last = point;
    }
    lengths
}

fn parameter(lengths: &[f32; STEPS + 1], distance: f32) -> f32 {
    let i = lengths.iter().rposition(|&l| l <= distance).unwrap().min(STEPS - 1);
    (i as f32 + (distance - lengths[i]) / (lengths[i + 1] - lengths[i])) / STEPS as f32
}

fn cut(fraction: f32) -> Vec<Segment> {
    let tables: Vec<_> = LOGO.iter().map(table).collect();
    let mut remaining = fraction * tables.iter().map(|t| t[STEPS]).sum::<f32>();
    let mut parts = Vec::new();
    for (segment, lengths) in LOGO.iter().zip(&tables) {
        if remaining <= 0.0 {
            break;
        }
        parts.push(if remaining >= lengths[STEPS] {
            *segment
        } else {
            split(segment, parameter(lengths, remaining))
        });
        remaining -= lengths[STEPS];
    }
    parts
}

pub fn ease(x: f32) -> f32 {
    if x < 0.5 {
        4.0 * x * x * x
    } else {
        1.0 - (2.0 - 2.0 * x).powi(3) / 2.0
    }
}

pub fn partial(fraction: f32) -> String {
    let parts = cut(fraction);
    let mut commands = String::new();
    if let Some(first) = parts.first() {
        write!(commands, "M {} {}", first[0][0], first[0][1]).unwrap();
    }
    for [_, a, b, c] in parts {
        write!(commands, " C {} {} {} {} {} {}", a[0], a[1], b[0], b[1], c[0], c[1]).unwrap();
    }
    commands
}

#[cfg(test)]
mod tests {
    use super::*;

    fn length(parts: &[Segment]) -> f32 {
        parts.iter().map(|segment| table(segment)[STEPS]).sum()
    }

    #[test]
    fn partial_paths_cover_the_asked_fraction() {
        assert!(partial(0.0).is_empty());
        assert_eq!(partial(1.0).matches('C').count(), 10);
        assert!(partial(1.0).starts_with("M 96.7902 24.4236 C"));
        assert!(partial(1.0).ends_with("213.0902 125.4436"));
        let total = length(&cut(1.0));
        for fraction in [0.1, 0.33, 0.5, 0.9] {
            assert!((length(&cut(fraction)) / total - fraction).abs() < 0.01);
        }
        let whole = split(&LOGO[3], 1.0);
        assert!(whole.iter().flatten().zip(LOGO[3].iter().flatten()).all(|(a, b)| (a - b).abs() < 1e-3));
        let half = split(&LOGO[0], 0.5)[3];
        assert!((half[0] - 82.7115).abs() < 0.01 && (half[1] - 64.2124).abs() < 0.01);
        assert_eq!((ease(0.0), ease(0.5), ease(1.0)), (0.0, 0.5, 1.0));
    }
}
