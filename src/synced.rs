// A value last pushed to something outside nvright's own state (nvim, the
// window, the OS), so that it is pushed again only when it changes.
//
// It starts unknown: the first value is always pushed.
#[derive(Debug, Clone, PartialEq)]
pub struct Synced<T>(Option<T>);

impl<T> Default for Synced<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T: PartialEq + Clone> Synced<T> {
    // Records `value`, and returns it if it differs from the last one, which
    // means the caller is to push it.
    pub fn update(&mut self, value: T) -> Option<T> {
        if self.0.as_ref() == Some(&value) {
            return None;
        }
        self.0 = Some(value.clone());
        Some(value)
    }

    pub fn get(&self) -> Option<&T> {
        self.0.as_ref()
    }

    // Forgets the last value, so that the next one is pushed whatever it is.
    pub fn forget(&mut self) {
        self.0 = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pushes_the_first_value_and_then_only_changes() {
        let mut s = Synced::default();
        assert_eq!(s.update(1), Some(1));
        assert_eq!(s.update(1), None);
        assert_eq!(s.update(2), Some(2));
        assert_eq!(s.get(), Some(&2));
        s.forget();
        assert_eq!(s.update(2), Some(2));
    }
}
