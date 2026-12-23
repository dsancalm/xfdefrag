//! Lo único de Tauri que usa engine.rs: el canal por el que manda eventos.
//! Con esto, los módulos de gui/src-tauri/src se compilan sin tocar una línea.
pub mod ipc {
    pub struct Channel<T>(Box<dyn Fn(T) + Send + Sync>);
    impl<T> Channel<T> {
        pub fn new(f: impl Fn(T) + Send + Sync + 'static) -> Self {
            Self(Box::new(f))
        }
        pub fn send(&self, v: T) -> Result<(), ()> {
            (self.0)(v);
            Ok(())
        }
    }
}
