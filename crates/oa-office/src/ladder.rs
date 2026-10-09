//! Font sizes: the Chinese named sizes (字号) and relative changes (D2).
//!
//! Chinese typesetting names sizes rather than giving points: 五号 is 10.5 pt, 小四 12 pt. "Make it
//! one size bigger" (增大一号) means the next named size up, not "+1 pt", which is why
//! `size_steps` moves along this ladder. Every run starts from its own size, so a paragraph that
//! mixes 五号 and 小四 becomes 小四 and 四号.

crate::lenient_enum! {
    /// A Chinese named font size (字号). Digit forms are accepted too: "5号" is 五号, "小4" 小四.
    pub enum SizeName {
        /// 初号, 42 pt.
        ChuHao = "初号" ["0号", "初号字"],
        /// 小初, 36 pt.
        XiaoChu = "小初" ["小初号", "小0号", "小0"],
        /// 一号, 26 pt.
        YiHao = "一号" ["1号", "一号字"],
        /// 小一, 24 pt.
        XiaoYi = "小一" ["小一号", "小1号", "小1"],
        /// 二号, 22 pt.
        ErHao = "二号" ["2号", "二号字"],
        /// 小二, 18 pt.
        XiaoEr = "小二" ["小二号", "小2号", "小2"],
        /// 三号, 16 pt.
        SanHao = "三号" ["3号", "三号字"],
        /// 小三, 15 pt.
        XiaoSan = "小三" ["小三号", "小3号", "小3"],
        /// 四号, 14 pt.
        SiHao = "四号" ["4号", "四号字"],
        /// 小四, 12 pt.
        XiaoSi = "小四" ["小四号", "小4号", "小4"],
        /// 五号, 10.5 pt.
        WuHao = "五号" ["5号", "五号字"],
        /// 小五, 9 pt.
        XiaoWu = "小五" ["小五号", "小5号", "小5"],
        /// 六号, 7.5 pt.
        LiuHao = "六号" ["6号", "六号字"],
        /// 小六, 6.5 pt.
        XiaoLiu = "小六" ["小六号", "小6号", "小6"],
        /// 七号, 5.5 pt.
        QiHao = "七号" ["7号", "七号字"],
        /// 八号, 5 pt.
        BaHao = "八号" ["8号", "八号字"],
    }
}

impl SizeName {
    /// The size in points.
    pub const fn points(self) -> f32 {
        match self {
            SizeName::ChuHao => 42.0,
            SizeName::XiaoChu => 36.0,
            SizeName::YiHao => 26.0,
            SizeName::XiaoYi => 24.0,
            SizeName::ErHao => 22.0,
            SizeName::XiaoEr => 18.0,
            SizeName::SanHao => 16.0,
            SizeName::XiaoSan => 15.0,
            SizeName::SiHao => 14.0,
            SizeName::XiaoSi => 12.0,
            SizeName::WuHao => 10.5,
            SizeName::XiaoWu => 9.0,
            SizeName::LiuHao => 7.5,
            SizeName::XiaoLiu => 6.5,
            SizeName::QiHao => 5.5,
            SizeName::BaHao => 5.0,
        }
    }

    /// The named size exactly at `points`, if there is one (read-back shows "五号" for 10.5 pt).
    pub fn of_points(points: f32) -> Option<SizeName> {
        SizeName::ALL
            .iter()
            .copied()
            .find(|n| (n.points() - points).abs() < SNAP)
    }
}

/// The rungs `size_steps` moves along, smallest first: every named size in points.
pub const LADDER: [f32; 16] = [
    5.0, 5.5, 6.5, 7.5, 9.0, 10.5, 12.0, 14.0, 15.0, 16.0, 18.0, 22.0, 24.0, 26.0, 36.0, 42.0,
];

/// Two sizes closer than this are the same rung (Office reports sizes as floats).
const SNAP: f32 = 0.01;

/// Largest number of rungs one change may move (the ladder has 16).
pub const MAX_STEPS: i32 = 15;

/// What a format asks the size to become.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SizeSpec {
    /// An absolute size in points (`size`).
    Points(f32),
    /// A named size (`size_name`).
    Named(SizeName),
    /// Move this many rungs along [`LADDER`] from each run's own size (`size_steps`).
    Steps(i32),
    /// Add this many points to each run's own size (`size_delta`).
    Delta(f32),
}

impl SizeSpec {
    /// Whether the result depends on the size the text has now (steps, delta).
    pub fn is_relative(self) -> bool {
        matches!(self, SizeSpec::Steps(_) | SizeSpec::Delta(_))
    }
}

/// The new size of a run that is `current_pt` now.
///
/// Steps move along [`LADDER`]: from a size on a rung, `+1` is the next rung up; from a size
/// between two rungs, the first step lands on the next rung in the direction of travel. Stepping
/// past 初号 (42 pt) or below 八号 (5 pt) is refused, naming the end of the ladder. A delta must
/// leave a positive size. Program limits (Word 1–1638 pt …) are checked by the caller.
pub fn resolve(current_pt: f32, spec: SizeSpec) -> Result<f32, String> {
    match spec {
        SizeSpec::Points(p) => Ok(p),
        SizeSpec::Named(n) => Ok(n.points()),
        SizeSpec::Delta(d) => {
            let out = current_pt + d;
            if out <= 0.0 || !out.is_finite() {
                return Err(format!(
                    "size_delta {d} pt from {current_pt} pt leaves no size; the text is {current_pt} pt"
                ));
            }
            Ok(out)
        }
        SizeSpec::Steps(0) => {
            Err("size_steps 0 changes nothing; give +1 to go one size up or -1 to go one down".into())
        }
        SizeSpec::Steps(n) if n > 0 => {
            let Some(first) = LADDER.iter().position(|r| *r > current_pt + SNAP) else {
                return Err(top_error(current_pt, n));
            };
            let target = first + usize::try_from(n - 1).unwrap_or(usize::MAX);
            LADDER
                .get(target)
                .copied()
                .ok_or_else(|| top_error(current_pt, n))
        }
        SizeSpec::Steps(n) => {
            let Some(first) = LADDER.iter().rposition(|r| *r < current_pt - SNAP) else {
                return Err(bottom_error(current_pt, n));
            };
            let back = usize::try_from(n.unsigned_abs() - 1).unwrap_or(usize::MAX);
            first
                .checked_sub(back)
                .and_then(|i| LADDER.get(i).copied())
                .ok_or_else(|| bottom_error(current_pt, n))
        }
    }
}

fn top_error(current_pt: f32, n: i32) -> String {
    format!(
        "size_steps +{n} from {current_pt} pt goes past 初号 (42 pt), the largest named size; give size in points for larger text"
    )
}

fn bottom_error(current_pt: f32, n: i32) -> String {
    format!(
        "size_steps {n} from {current_pt} pt goes below 八号 (5 pt), the smallest named size; give size in points for smaller text"
    )
}

/// Read a size the way people write it: "五号", "小四", "12", "12pt", "12 磅".
pub fn parse_size(raw: &str) -> Result<SizeSpec, String> {
    if let Ok(name) = SizeName::parse(raw) {
        return Ok(SizeSpec::Named(name));
    }
    // Not `normalize_name`: that would read the minus of "-3" as a separator.
    let key = raw.trim().to_lowercase();
    let number = key.trim_end_matches("pt").trim_end_matches('磅').trim_end();
    match number.parse::<f32>() {
        Ok(p) if p > 0.0 && p.is_finite() => Ok(SizeSpec::Points(p)),
        _ => Err(format!(
            "“{}” is not a size; give points (e.g. 12) or a named size: {}",
            raw.trim(),
            SizeName::names()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_sizes_have_their_points() {
        assert_eq!(SizeName::WuHao.points(), 10.5);
        assert_eq!(SizeName::XiaoSi.points(), 12.0);
        assert_eq!(SizeName::ChuHao.points(), 42.0);
        assert_eq!(SizeName::BaHao.points(), 5.0);
        assert_eq!(SizeName::parse("5号"), Ok(SizeName::WuHao));
        assert_eq!(SizeName::parse("小4"), Ok(SizeName::XiaoSi));
        assert_eq!(SizeName::parse("五号字"), Ok(SizeName::WuHao));
        assert_eq!(SizeName::of_points(10.5), Some(SizeName::WuHao));
        assert_eq!(SizeName::of_points(11.0), None);
        let mut rungs: Vec<f32> = SizeName::ALL.iter().map(|n| n.points()).collect();
        rungs.sort_by(f32::total_cmp);
        assert_eq!(rungs, LADDER.to_vec(), "the ladder is exactly the named sizes");
    }

    #[test]
    fn one_step_up_from_wuhao_is_xiaosi_and_back() {
        assert_eq!(resolve(10.5, SizeSpec::Steps(1)), Ok(12.0), "五号 + 1 = 小四");
        assert_eq!(resolve(12.0, SizeSpec::Steps(-1)), Ok(10.5), "小四 - 1 = 五号");
        assert_eq!(resolve(12.0, SizeSpec::Steps(2)), Ok(15.0), "小四 + 2 = 小三");
        assert_eq!(resolve(26.0, SizeSpec::Steps(2)), Ok(42.0));
    }

    #[test]
    fn a_size_between_rungs_snaps_in_the_direction_of_travel() {
        assert_eq!(resolve(11.0, SizeSpec::Steps(1)), Ok(12.0), "11 + 1 = 12");
        assert_eq!(resolve(11.0, SizeSpec::Steps(-1)), Ok(10.5), "11 - 1 = 10.5");
        assert_eq!(resolve(11.0, SizeSpec::Steps(2)), Ok(14.0));
        assert_eq!(resolve(13.0, SizeSpec::Steps(-2)), Ok(10.5));
        assert_eq!(
            resolve(3.0, SizeSpec::Steps(1)),
            Ok(5.0),
            "below the ladder, up lands on 八号"
        );
        assert_eq!(
            resolve(72.0, SizeSpec::Steps(-1)),
            Ok(42.0),
            "above it, down lands on 初号"
        );
        assert_eq!(
            resolve(10.505, SizeSpec::Steps(1)),
            Ok(12.0),
            "float noise is the same rung"
        );
    }

    #[test]
    fn stepping_off_the_ladder_is_refused_naming_its_end() {
        let e = resolve(42.0, SizeSpec::Steps(1)).unwrap_err();
        assert!(e.contains("初号") && e.contains("42"), "{e}");
        let e = resolve(5.0, SizeSpec::Steps(-1)).unwrap_err();
        assert!(e.contains("八号"), "{e}");
        assert!(resolve(26.0, SizeSpec::Steps(3)).is_err());
        assert!(
            resolve(10.5, SizeSpec::Steps(0)).is_err(),
            "0 steps is a mistake, not a no-op"
        );
        assert!(resolve(72.0, SizeSpec::Steps(1)).is_err());
    }

    #[test]
    fn deltas_and_absolute_sizes_resolve_directly() {
        assert_eq!(resolve(12.0, SizeSpec::Delta(2.0)), Ok(14.0));
        assert_eq!(resolve(12.0, SizeSpec::Delta(-1.5)), Ok(10.5));
        assert!(resolve(5.0, SizeSpec::Delta(-5.0)).is_err());
        assert_eq!(resolve(12.0, SizeSpec::Points(30.0)), Ok(30.0));
        assert_eq!(resolve(12.0, SizeSpec::Named(SizeName::SanHao)), Ok(16.0));
        assert!(SizeSpec::Steps(1).is_relative());
        assert!(!SizeSpec::Named(SizeName::SanHao).is_relative());
    }

    #[test]
    fn sizes_are_read_as_names_or_points() {
        assert_eq!(parse_size("小四"), Ok(SizeSpec::Named(SizeName::XiaoSi)));
        assert_eq!(parse_size("12"), Ok(SizeSpec::Points(12.0)));
        assert_eq!(parse_size("12pt"), Ok(SizeSpec::Points(12.0)));
        assert_eq!(parse_size("12 磅"), Ok(SizeSpec::Points(12.0)));
        assert!(parse_size("huge").is_err());
        assert!(parse_size("-3").is_err());
    }
}
