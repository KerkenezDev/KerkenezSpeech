pub mod resampler;
pub mod wasapi;

#[derive(Debug, Clone)]
pub struct AudioDeviceItem {
    pub index: i32,
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone)]
pub enum AudioEvent {
    Chunk(Vec<f32>),
    Stopped(Option<String>),
}
