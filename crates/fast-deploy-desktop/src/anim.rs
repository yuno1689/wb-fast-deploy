//! 弹簧物理：Apple 的动画不是定时器，是"朝目标收敛的物理量"。
//!
//! 参数用 Apple 的 (response, damping ratio) 语义而非 (stiffness, damping)：
//! response 是"趋近目标的时间尺度"，damping 1.0 临界阻尼不弹、0.8 允许轻微过冲。
//! 换算：k = (2π / response)²，c = 4π·ζ / response（质量取 1）。
//!
//! 弹簧天生可打断：目标随时可改，当前 x/v 就是动画的真实位置——
//! 这正是 Apple 要求的"从屏幕实时位置开始新动画"，不需要额外记录进度。

use std::collections::HashMap;

use crate::a11y;

pub fn reduced_motion() -> bool {
    a11y::prefs().reduced_motion
}

#[derive(Clone, Copy, Debug)]
pub struct Spring {
    pub x: f32,
    pub v: f32,
    target: f32,
    k: f32,
    c: f32,
}

impl Spring {
    pub fn new(x: f32, response: f32, zeta: f32) -> Self {
        let response = response.max(0.01);
        Self {
            x,
            v: 0.0,
            target: x,
            k: (2.0 * std::f32::consts::PI / response).powi(2),
            c: 4.0 * std::f32::consts::PI * zeta / response,
        }
    }

    pub fn to(&mut self, target: f32) {
        self.target = target;
    }

    /// 推进一格；返回是否还在动（用来决定要不要继续要帧）
    pub fn step(&mut self, dt: f32) -> bool {
        self.step_with(dt, reduced_motion())
    }

    /// 显式指定是否减弱动效：单测不该依赖本机系统设置
    pub fn step_with(&mut self, dt: f32, reduced: bool) -> bool {
        if reduced {
            self.x = self.target;
            self.v = 0.0;
            return false;
        }
        // 单帧最多推进 1/30s；再大的 dt 说明窗口被挂起过，硬跳过去比抖一下好
        let dt = dt.clamp(0.0, 1.0 / 30.0);
        // 子步进：显式积分在 k 很大时（response 0.2 → k≈987）会发散，切碎到 1/240 内稳定
        let steps = ((dt / (1.0 / 240.0)).ceil() as usize).max(1);
        let h = dt / steps as f32;
        for _ in 0..steps {
            let a = -self.k * (self.x - self.target) - self.c * self.v;
            self.v += a * h;
            self.x += self.v * h;
        }
        let settled = (self.x - self.target).abs() < 0.002 && self.v.abs() < 0.02;
        if settled {
            self.x = self.target;
            self.v = 0.0;
        }
        !settled
    }
}

/// 按控件 id 存弹簧：id 稳定则动画跨帧连续，不留每帧新建的状态
#[derive(Default)]
pub struct Springs {
    map: HashMap<u64, Spring>,
    pub active: bool,
}

impl Springs {
    /// 取（或建）一个朝 `target` 收敛的弹簧值。
    ///
    /// 目标一变就立刻把 `active` 置真：`advance()` 是在本帧开头跑的，
    /// 那时还不知道这一帧会改目标；不在这里补一刀，新起的动画会卡在第一帧不动
    /// （页面淡入只画到 10% 就再也不重绘，就是这么来的）。
    pub fn get(&mut self, id: u64, target: f32, response: f32, zeta: f32) -> f32 {
        let s = self
            .map
            .entry(id)
            .or_insert_with(|| Spring::new(target, response, zeta));
        if (s.target - target).abs() > f32::EPSILON {
            s.to(target);
            self.active = true;
        }
        s.x
    }

    /// 把某个 id 的弹簧硬置成 `x`：新元素入场（弹窗从 0 起弹）必须这样起手，
    /// 否则 `get` 第一次就把 target 当起点，动画等于没做。
    pub fn seed(&mut self, id: u64, x: f32, response: f32, zeta: f32) {
        self.map.insert(id, Spring::new(x, response, zeta));
    }

    pub fn advance(&mut self, dt: f32) {
        let mut active = false;
        for s in self.map.values_mut() {
            if s.step(dt) {
                active = true;
            }
        }
        self.active = active;
    }

    pub fn is_active(&self) -> bool {
        self.active
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converges_without_overshoot_at_critical_damping() {
        let mut s = Spring::new(0.0, 0.3, 1.0);
        s.to(1.0);
        let mut max = 0.0f32;
        for _ in 0..400 {
            s.step_with(1.0 / 60.0, false);
            max = max.max(s.x);
        }
        assert!((s.x - 1.0).abs() < 0.01, "应停在 1.0，实际 {}", s.x);
        assert!(max <= 1.0001, "临界阻尼不应过冲，峰值 {max}");
    }

    #[test]
    fn underdamped_overshoots() {
        let mut s = Spring::new(0.0, 0.3, 0.55);
        s.to(1.0);
        let mut max = 0.0f32;
        for _ in 0..400 {
            s.step_with(1.0 / 60.0, false);
            max = max.max(s.x);
        }
        assert!(max > 1.02, "低阻尼应有可见过冲，峰值 {max}");
    }

    #[test]
    fn reduced_motion_jumps_straight_to_target() {
        let mut s = Spring::new(0.0, 0.4, 1.0);
        s.to(1.0);
        assert!(!s.step_with(1.0 / 60.0, true), "减弱动效下第一帧就该停");
        assert_eq!(s.x, 1.0);
        assert_eq!(s.v, 0.0);
    }

    #[test]
    fn seeded_spring_starts_from_given_position() {
        let mut springs = Springs::default();
        springs.seed(7, 0.0, 0.3, 0.8);
        // 第一次取值不能直接等于目标，否则弹窗"入场"是一帧闪现
        let first = springs.get(7, 1.0, 0.3, 0.8);
        assert_eq!(first, 0.0);
        for _ in 0..120 {
            springs.advance(1.0 / 60.0);
        }
        assert!((springs.get(7, 1.0, 0.3, 0.8) - 1.0).abs() < 0.01);
    }

    #[test]
    fn retarget_marks_springs_active_in_the_same_frame() {
        // 改目标的那一帧必须立刻标记"还在动"，否则下一次不再要帧，动画停在原地
        let mut springs = Springs::default();
        springs.seed(11, 0.0, 0.4, 1.0);
        springs.advance(1.0 / 60.0);
        assert!(!springs.is_active(), "还没给目标时不该在动");
        springs.get(11, 1.0, 0.4, 1.0);
        assert!(springs.is_active(), "这一帧改了目标，必须立刻算作在动");
    }

    #[test]
    fn retarget_keeps_position_and_velocity() {
        // Apple 的"动画可打断"：中途改目标，位置与速度都必须留在原地继续走，
        // 不能把元素拉回起点重播——这就是不需要额外记录进度值的原因。
        let mut s = Spring::new(0.0, 0.4, 1.0);
        s.to(1.0);
        for _ in 0..6 {
            s.step_with(1.0 / 60.0, false);
        }
        let (x0, v0) = (s.x, s.v);
        assert!(v0 > 0.0, "此时应正在加速");
        s.to(0.0);
        assert_eq!(s.x, x0, "改目标不该动位置");
        assert_eq!(s.v, v0, "改目标不该丢速度");
        s.step_with(1.0 / 60.0, false);
        assert!(s.x > x0, "应带着原速度继续往外冲，{} -> {}", x0, s.x);
    }
}
