//! See [`answer`].

#[cfg(feature = "broken")]
compile_error!("this feature doesn't build");

pub fn answer() -> u32 {
    42
}

#[cfg(test)]
mod tests {
    #[test]
    fn passes() {
        assert_eq!(super::answer(), 42);
    }
}
