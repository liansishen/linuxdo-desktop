//! 指数阻尼平滑滚动物理驱动器：静止后自动停帧休眠，保证无额外持续 GPU 重绘开销。

use std::time::Instant;

/// 指数阻尼平滑滚动驱动器。
///
/// 约定偏移量 `y` 为负值（与 GPUI `ScrollHandle` 一致：`0.0` 在顶部，`-max_offset_y` 在最底部）。
#[derive(Debug, Clone, Default)]
pub(crate) struct SmoothScrollDriver {
    pub current_y: f32,
    pub target_y: f32,
    pub max_offset_y: f32,
    pub active: bool,
    pub total_anim_frames: u64,
    pub last_burst_frames: u32,
    pub current_burst_frames: u32,
    pub last_step_ms: f32,
    last_tick_at: Option<Instant>,
}

impl SmoothScrollDriver {
    /// 创建一个静止的驱动器实例。
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// 重置驱动位置与状态计数。
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    /// 注入一次鼠标滚轮或触控板像素增量，更新目标位置并激活阻尼动画。
    pub(crate) fn push_wheel_delta(
        &mut self,
        actual_offset_y: f32,
        delta_y: f32,
        max_offset_y: f32,
    ) {
        self.max_offset_y = max_offset_y.max(0.0);
        let clamped_actual = actual_offset_y.clamp(-self.max_offset_y, 0.0);
        if !self.active || (clamped_actual - self.current_y).abs() > 64.0 {
            self.current_y = clamped_actual;
            self.target_y = clamped_actual;
            self.current_burst_frames = 0;
        }
        self.target_y = (self.target_y + delta_y).clamp(-self.max_offset_y, 0.0);
        if (self.target_y - self.current_y).abs() > 0.35 {
            self.active = true;
            if self.last_tick_at.is_none() {
                self.last_tick_at = Some(Instant::now());
            }
        } else {
            self.current_y = self.target_y;
            self.active = false;
            self.last_tick_at = None;
        }
    }

    /// 基于真实经过时间步进一帧，并记录单帧物理计算耗时。
    pub(crate) fn tick(&mut self, damping_percent: u8) -> (f32, bool) {
        let now = Instant::now();
        let dt_secs = self
            .last_tick_at
            .map_or(1.0 / 60.0, |prev| now.saturating_duration_since(prev).as_secs_f32());
        self.last_tick_at = Some(now);
        let (next_y, keep_going) = self.step(dt_secs, damping_percent);
        self.last_step_ms = now.elapsed().as_secs_f32() * 1000.0;
        if !keep_going {
            self.last_tick_at = None;
        }
        (next_y, keep_going)
    }

    /// 按固定时间步 `dt_secs` 与阻尼系数百分比（10~45）推进位置；收敛时自动对齐并停帧。
    pub(crate) fn step(&mut self, dt_secs: f32, damping_percent: u8) -> (f32, bool) {
        let dt = dt_secs.clamp(0.001, 0.05);
        let alpha = f32::from(damping_percent.clamp(10, 45)) / 100.0;
        let factor = (1.0 - (1.0 - alpha).powf(dt * 60.0)).clamp(0.05, 1.0);
        let diff = self.target_y - self.current_y;

        if !self.active || diff.abs() < 0.5 {
            self.current_y = self.target_y.clamp(-self.max_offset_y, 0.0);
            self.active = false;
            self.last_tick_at = None;
            if self.current_burst_frames > 0 {
                self.last_burst_frames = self.current_burst_frames;
                self.current_burst_frames = 0;
            }
            return (self.current_y, false);
        }

        self.current_y = (self.current_y + diff * factor).clamp(-self.max_offset_y, 0.0);
        self.total_anim_frames = self.total_anim_frames.saturating_add(1);
        self.current_burst_frames = self.current_burst_frames.saturating_add(1);

        let remaining = (self.target_y - self.current_y).abs();
        if remaining < 0.5 {
            self.current_y = self.target_y.clamp(-self.max_offset_y, 0.0);
            self.active = false;
            self.last_tick_at = None;
            self.last_burst_frames = self.current_burst_frames;
            self.current_burst_frames = 0;
            return (self.current_y, false);
        }

        (self.current_y, true)
    }
}

#[cfg(test)]
mod tests {
    use super::SmoothScrollDriver;

    #[test]
    fn smooth_scroll_converges_and_stops_automatically() {
        let mut driver = SmoothScrollDriver::new();
        driver.push_wheel_delta(0.0, -240.0, 1000.0);
        assert!(driver.active);
        assert_eq!(driver.target_y, -240.0);

        let mut still_running = true;
        let mut steps = 0usize;
        while still_running && steps < 200 {
            let (_y, active) = driver.step(1.0 / 60.0, 22);
            still_running = active;
            steps += 1;
        }
        assert!(!still_running);
        assert!(!driver.active);
        assert_eq!(driver.current_y, -240.0);
        assert!(driver.total_anim_frames > 2);
        assert!(driver.last_burst_frames > 2);
        assert_eq!(driver.current_burst_frames, 0);
    }

    #[test]
    fn smooth_scroll_clamps_bounds_both_ends() {
        let mut driver = SmoothScrollDriver::new();
        driver.push_wheel_delta(-10.0, 150.0, 800.0);
        assert_eq!(driver.target_y, 0.0);

        driver.push_wheel_delta(-700.0, -500.0, 800.0);
        assert_eq!(driver.target_y, -800.0);
    }
}
