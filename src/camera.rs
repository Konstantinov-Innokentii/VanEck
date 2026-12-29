//! Frames from the Mac's built-in camera.

use std::cell::RefCell;

use anyhow::{Context, Result, ensure};
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
use objc2_av_foundation::{
    AVCaptureCenterStageControlMode, AVCaptureConnection, AVCaptureDevice, AVCaptureDeviceInput,
    AVCaptureDevicePosition, AVCaptureDeviceTypeBuiltInWideAngleCamera, AVCaptureOutput,
    AVCaptureSession, AVCaptureSessionPreset1280x720, AVCaptureVideoDataOutput,
    AVCaptureVideoDataOutputSampleBufferDelegate, AVMediaTypeVideo,
};
use objc2_core_media::CMSampleBuffer;
use objc2_core_video::{
    CVPixelBuffer, kCVPixelBufferPixelFormatTypeKey, kCVPixelFormatType_32BGRA,
};
use objc2_foundation::{NSDictionary, NSNumber, NSString};

use crate::eyes::ns_error;

type OnFrame = Box<dyn FnMut(&CVPixelBuffer) + Send>;

define_class!(
    // SAFETY: NSObject has no subclassing requirements.
    #[unsafe(super(NSObject))]
    #[name = "VanEckFrameReceiver"]
    #[ivars = RefCell<OnFrame>]
    struct FrameReceiver;

    unsafe impl NSObjectProtocol for FrameReceiver {}

    unsafe impl AVCaptureVideoDataOutputSampleBufferDelegate for FrameReceiver {
        #[unsafe(method(captureOutput:didOutputSampleBuffer:fromConnection:))]
        fn frame(&self, _: &AVCaptureOutput, sample: &CMSampleBuffer, _: &AVCaptureConnection) {
            // The camera's queue is serial, so the callback is never re-entered.
            if let Some(image) = unsafe { sample.image_buffer() } {
                autoreleasepool(|_| (self.ivars().borrow_mut())(&image));
            }
        }
    }
);

impl FrameReceiver {
    fn new(on_frame: OnFrame) -> Retained<Self> {
        let this = Self::alloc().set_ivars(RefCell::new(on_frame));
        // SAFETY: NSObject's designated initialiser.
        unsafe { msg_send![super(this), init] }
    }
}

/// The running camera. Dropping it turns the camera off.
pub struct Camera {
    session: Session,
    output: Retained<AVCaptureVideoDataOutput>,
    control: DispatchRetained<DispatchQueue>,
    // The output does not keep its delegate alive.
    _receiver: Retained<FrameReceiver>,
}

struct Session(Retained<AVCaptureSession>);

// SAFETY: Apple documents starting and stopping a session on a background queue.
unsafe impl Send for Session {}

impl Session {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }

    /// Returns whether the camera is running.
    fn start(&self) -> bool {
        unsafe {
            self.0.startRunning();
            self.0.isRunning()
        }
    }

    fn stop(&self) {
        unsafe { self.0.stopRunning() };
    }
}

impl Camera {
    /// Calls `on_frame` on a background queue for each frame, dropping frames
    /// that arrive while it is busy, or `on_failure` when the camera does not
    /// start. Needs camera permission.
    pub fn start(
        on_frame: impl FnMut(&CVPixelBuffer) + Send + 'static,
        on_failure: impl FnOnce() + Send + 'static,
    ) -> Result<Self> {
        // Center Stage pans and zooms the picture to follow the user, which
        // would look like head movement. This applies to VanEck only.
        unsafe {
            AVCaptureDevice::setCenterStageControlMode(AVCaptureCenterStageControlMode::App);
            AVCaptureDevice::setCenterStageEnabled(false);
        }
        let device = unsafe {
            AVCaptureDevice::defaultDeviceWithDeviceType_mediaType_position(
                AVCaptureDeviceTypeBuiltInWideAngleCamera,
                AVMediaTypeVideo,
                AVCaptureDevicePosition::Unspecified,
            )
        }
        .context("The built-in camera is not available. Open the lid and try again.")?;
        let input = unsafe { AVCaptureDeviceInput::deviceInputWithDevice_error(&device) }
            .map_err(|e| ns_error("The built-in camera could not be used", &e))?;

        let receiver = FrameReceiver::new(Box::new(on_frame));
        let frames = DispatchQueue::new("vaneck.frames", None);
        let output = unsafe { AVCaptureVideoDataOutput::new() };
        let format = NSNumber::new_u32(kCVPixelFormatType_32BGRA);
        let session = unsafe { AVCaptureSession::new() };
        unsafe {
            let key: &NSString = kCVPixelBufferPixelFormatTypeKey.as_ref();
            let format: &AnyObject = &format;
            output.setVideoSettings(Some(&NSDictionary::from_slices(&[key], &[format])));
            output.setAlwaysDiscardsLateVideoFrames(true);
            output.setSampleBufferDelegate_queue(
                Some(ProtocolObject::from_ref(&*receiver)),
                Some(&frames),
            );
            session.beginConfiguration();
            let fits = session.canAddInput(&input) && session.canAddOutput(&output);
            if fits {
                session.addInput(&input);
                session.addOutput(&output);
                if session.canSetSessionPreset(AVCaptureSessionPreset1280x720) {
                    session.setSessionPreset(AVCaptureSessionPreset1280x720);
                }
            }
            session.commitConfiguration();
            ensure!(fits, "The built-in camera could not be set up.");
        }

        // Starting and stopping block, so they happen in order off the main thread.
        let control = DispatchQueue::new("vaneck.camera", None);
        let session = Session(session);
        let starting = session.clone();
        control.exec_async(move || {
            if !starting.start() {
                on_failure();
            }
        });
        Ok(Self {
            session,
            output,
            control,
            _receiver: receiver,
        })
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        unsafe { self.output.setSampleBufferDelegate_queue(None, None) };
        let session = self.session.clone();
        self.control.exec_async(move || session.stop());
    }
}
