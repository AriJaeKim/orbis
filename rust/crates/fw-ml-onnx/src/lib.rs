pub mod bge;
#[cfg(feature = "inference")]
mod gliclass;
#[cfg(feature = "inference")]
pub use gliclass::OnnxGliClassClassifier;
#[cfg(feature = "inference")]
mod runtime;

#[cfg(any(feature = "inference", test))]
mod idle;
