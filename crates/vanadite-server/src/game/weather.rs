//! Overworld weather, shared by all players in the dimension.
use super::{Game, player::Player};
use vanadite_packets::play::{GameEvent, game_event::*};

fn events(weather: u8) -> [GameEvent; 3] {
    [
        GameEvent {
            event: if weather == 0 { STOP_RAIN } else { START_RAIN },
            value: 0.0,
        },
        GameEvent {
            event: RAIN_LEVEL,
            value: if weather == 0 { 0.0 } else { 1.0 },
        },
        GameEvent {
            event: THUNDER_LEVEL,
            value: if weather == 2 { 1.0 } else { 0.0 },
        },
    ]
}

impl Game {
    pub(super) fn send_weather(&self, player: &mut Player) {
        for event in events(self.level.weather) {
            player.send(&event)
        }
    }

    pub(super) fn set_weather(&mut self, kind: u8, duration: Option<i32>) {
        self.level.weather = kind;
        self.level.weather_ticks = duration.unwrap_or_else(|| {
            let (base, range) = match kind {
                0 => (12000, 168001),
                1 => (12000, 12001),
                _ => (3600, 12001),
            };
            base + (self.rng.next_u64() % range) as i32
        });
        for event in events(kind) {
            self.broadcast(&event)
        }
    }

    pub(super) fn tick_weather(&mut self) {
        if !self.level.advance_weather {
            return;
        }
        if self.level.weather_ticks > 0 {
            self.level.weather_ticks -= 1;
            if self.level.weather_ticks > 0 {
                return;
            }
            let next = if self.level.weather != 0 {
                0
            } else if self.rng.next_u64().is_multiple_of(8) {
                2
            } else {
                1
            };
            self.set_weather(next, None);
        } else {
            self.set_weather(self.level.weather, None);
        }
    }
}
