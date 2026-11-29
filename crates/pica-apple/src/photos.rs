//! The system photo library through PhotoKit, read only (ADR-0019).
//!
//! Every call blocks its thread until PhotoKit answers, which can mean waiting
//! for a download from iCloud, or for someone to answer the permission prompt.

use std::cell::RefCell;
use std::path::Path;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use block2::RcBlock;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyObject, Bool};
use objc2_app_kit::NSImage;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{
    ns_string, NSArray, NSBundle, NSData, NSDateFormatter, NSDictionary, NSError, NSSortDescriptor,
    NSString,
};
use objc2_image_io::CGImagePropertyOrientation;
use objc2_photos::{
    PHAccessLevel, PHAsset, PHAssetMediaType, PHAssetResource, PHAssetResourceType,
    PHAuthorizationStatus, PHFetchOptions, PHImageContentMode, PHImageErrorKey, PHImageManager,
    PHImageRequestOptions, PHImageRequestOptionsDeliveryMode, PHImageRequestOptionsResizeMode,
    PHImageRequestOptionsVersion, PHPhotoLibrary,
};
use pica_core::description;
use pica_core::error::check_cancelled;
use pica_core::fit::FIT_TARGET_FRACTION;
use pica_core::library::Original;
use pica_core::metadata::exif_payload_from_bytes;
use pica_core::{DecodeTarget, DecodedFrame, LibraryItem, PhotoLibrary, PicaError, Result};

use crate::{bitmap, imageio};

/// Long edge asked for when only something quick to show is wanted.
const PREVIEW_EDGE: u32 = 320;

/// What a result handler was given: the value, or why there is none.
type Answer<T> = Rc<RefCell<Option<std::result::Result<T, Option<String>>>>>;

/// The Mac's photo library.
#[derive(Debug, Default)]
pub struct PhotoKitLibrary;

fn failed(message: impl Into<String>) -> PicaError {
    PicaError::Library(message.into())
}

/// macOS ends a process that asks for the library without a usage description,
/// and charges a request made from a terminal to the terminal. So only a Pica
/// started as an app may ask.
fn check_can_ask() -> Result<()> {
    let bundle = NSBundle::mainBundle();
    let described = bundle
        .objectForInfoDictionaryKey(ns_string!("NSPhotoLibraryUsageDescription"))
        .is_some();
    let identifier = bundle.bundleIdentifier().map(|id| id.to_string());
    let launched_as_itself =
        identifier.is_some() && std::env::var("__CFBundleIdentifier").ok() == identifier;
    if described && launched_as_itself {
        Ok(())
    } else {
        Err(failed(
            "To open Apple Photos, start Pica.app from Finder or with the “open” command.",
        ))
    }
}

/// Asks for access if that has not been decided yet.
fn authorize() -> Result<()> {
    check_can_ask()?;
    let level = PHAccessLevel::ReadWrite;
    // SAFETY: a class method with a valid access level.
    let mut status = unsafe { PHPhotoLibrary::authorizationStatusForAccessLevel(level) };
    if status == PHAuthorizationStatus::NotDetermined {
        let (answer, answered) = mpsc::channel();
        let handler = RcBlock::new(move |status: PHAuthorizationStatus| {
            let _ = answer.send(status);
        });
        // SAFETY: the handler only sends on a channel, which any thread may do.
        unsafe { PHPhotoLibrary::requestAuthorizationForAccessLevel_handler(level, &handler) };
        status = answered
            .recv()
            .map_err(|_| failed("macOS did not answer the request for your photos."))?;
    }
    match status {
        PHAuthorizationStatus::Authorized | PHAuthorizationStatus::Limited => Ok(()),
        PHAuthorizationStatus::Restricted => Err(failed(
            "This Mac does not allow apps to read the photo library.",
        )),
        _ => Err(failed(
            "Pica may not read your photos. Allow it in System Settings → Privacy & Security \
             → Photos, then try again.",
        )),
    }
}

fn find(item: &LibraryItem) -> Result<Retained<PHAsset>> {
    let identifiers = NSArray::from_retained_slice(&[NSString::from_str(&item.id)]);
    // SAFETY: an array of identifiers and no options.
    let found = unsafe { PHAsset::fetchAssetsWithLocalIdentifiers_options(&identifiers, None) };
    // SAFETY: the result is used on this thread only.
    unsafe { found.firstObject() }.ok_or_else(|| failed("this picture is no longer in the library"))
}

/// The size of a picture as Photos shows it.
fn pixel_size(asset: &PHAsset) -> (u32, u32) {
    // SAFETY: plain properties of a fetched asset.
    let (width, height) = unsafe { (asset.pixelWidth(), asset.pixelHeight()) };
    let side = |value: usize| u32::try_from(value).unwrap_or(u32::MAX).max(1);
    (side(width), side(height))
}

/// Options for a request answered before the call returns. A download stops
/// once `cancel` is set.
///
/// The options must not outlive `cancel`.
fn options(
    delivery: PHImageRequestOptionsDeliveryMode,
    network: bool,
    cancel: &AtomicBool,
) -> Retained<PHImageRequestOptions> {
    let flag = std::ptr::from_ref(cancel) as usize;
    let progress = RcBlock::new(
        move |_done: f64, _error: *mut NSError, stop: NonNull<Bool>, _info: *mut NSDictionary| {
            // SAFETY: progress is only reported during the synchronous request,
            // while the caller still borrows the flag; `stop` is PhotoKit's.
            unsafe {
                if (*(flag as *const AtomicBool)).load(Ordering::Relaxed) {
                    stop.as_ptr().write(Bool::YES);
                }
            }
        },
    );
    // SAFETY: setters on options this function owns; the block is copied by the
    // property.
    unsafe {
        let options = PHImageRequestOptions::new();
        options.setSynchronous(true);
        options.setVersion(PHImageRequestOptionsVersion::Current);
        options.setDeliveryMode(delivery);
        options.setResizeMode(PHImageRequestOptionsResizeMode::Fast);
        options.setNetworkAccessAllowed(network);
        options.setProgressHandler(RcBlock::as_ptr(&progress));
        options
    }
}

/// Why PhotoKit gave nothing, in its own words if it said.
fn reason(info: *mut NSDictionary) -> Option<String> {
    // SAFETY: PhotoKit passes a valid dictionary or null.
    let info = unsafe { info.as_ref() }?;
    // SAFETY: a constant string exported by Photos.
    let key: &AnyObject = unsafe { PHImageErrorKey }.as_ref();
    let error = info.objectForKey(key)?;
    let error = error.downcast_ref::<NSError>()?;
    Some(error.localizedDescription().to_string())
}

/// The pixels of the largest representation of an image.
fn pixels_of(image: &NSImage) -> std::result::Result<bitmap::Pixels, String> {
    let largest = image
        .representations()
        .iter()
        .map(|rep| (rep.pixelsWide(), rep.pixelsHigh()))
        .max_by_key(|(width, height)| width.saturating_mul(*height))
        .ok_or("the picture is empty")?;
    // Asking for that many points picks the representation at full size.
    let mut area = CGRect::new(
        CGPoint::new(0.0, 0.0),
        CGSize::new(largest.0 as f64, largest.1 as f64),
    );
    // SAFETY: `area` is valid for the call and no context or hints are passed.
    let image = unsafe { image.CGImageForProposedRect_context_hints(&mut area, None, None) }
        .ok_or("the picture cannot be drawn")?;
    bitmap::to_srgb(&image)
}

/// A picture no larger than needed for `edge`, from a local copy if one will
/// do. `None` when nothing is available without the network.
fn request_image(
    asset: &PHAsset,
    edge: u32,
    delivery: PHImageRequestOptionsDeliveryMode,
    network: bool,
    cancel: &AtomicBool,
) -> Result<Option<DecodedFrame>> {
    let answer: Answer<bitmap::Pixels> = Rc::default();
    let slot = answer.clone();
    let handler = RcBlock::new(move |image: *mut NSImage, info: *mut NSDictionary| {
        // SAFETY: PhotoKit passes a valid image or null.
        let result = match unsafe { image.as_ref() } {
            Some(image) => pixels_of(image).map_err(Some),
            None => Err(reason(info)),
        };
        *slot.borrow_mut() = Some(result);
    });
    let options = options(delivery, network, cancel);
    let size = CGSize::new(f64::from(edge), f64::from(edge));
    // SAFETY: the request is synchronous, so the handler runs on this thread
    // before the call returns.
    unsafe {
        PHImageManager::defaultManager()
            .requestImageForAsset_targetSize_contentMode_options_resultHandler(
                asset,
                size,
                PHImageContentMode::AspectFit,
                Some(&options),
                &handler,
            );
    }
    check_cancelled(cancel)?;
    let result = answer.borrow_mut().take();
    match result {
        Some(Ok(pixels)) => {
            let (width, height) = pixel_size(asset);
            Ok(Some(DecodedFrame {
                width: pixels.width,
                height: pixels.height,
                pixels_rgba8: pixels.rgba,
                is_preview: false,
                orientation: 1,
                icc_applied: true,
                source_width: width,
                source_height: height,
            }))
        }
        Some(Err(Some(message))) => Err(failed(message)),
        Some(Err(None)) | None => Ok(None),
    }
}

/// The picture's file as Photos would export it.
fn request_data(asset: &PHAsset, cancel: &AtomicBool) -> Result<Vec<u8>> {
    let answer: Answer<Vec<u8>> = Rc::default();
    let slot = answer.clone();
    let handler = RcBlock::new(
        move |data: *mut NSData,
              _type: *mut NSString,
              _orientation: CGImagePropertyOrientation,
              info: *mut NSDictionary| {
            // SAFETY: PhotoKit passes valid data or null.
            let result = match unsafe { data.as_ref() } {
                Some(data) => Ok(data.to_vec()),
                None => Err(reason(info)),
            };
            *slot.borrow_mut() = Some(result);
        },
    );
    let options = options(
        PHImageRequestOptionsDeliveryMode::HighQualityFormat,
        true,
        cancel,
    );
    // SAFETY: as in `request_image`.
    unsafe {
        PHImageManager::defaultManager()
            .requestImageDataAndOrientationForAsset_options_resultHandler(
                asset,
                Some(&options),
                &handler,
            );
    }
    check_cancelled(cancel)?;
    let result = answer.borrow_mut().take();
    match result {
        Some(Ok(bytes)) => Ok(bytes),
        Some(Err(Some(message))) => Err(failed(message)),
        Some(Err(None)) | None => Err(failed("Photos did not provide this picture")),
    }
}

/// The name the picture had when it came into the library.
fn original_stem(asset: &PHAsset) -> Option<String> {
    // SAFETY: lists the resources of a fetched asset.
    let resources = unsafe { PHAssetResource::assetResourcesForAsset(asset) };
    let photo = resources
        .iter()
        // SAFETY: a plain property.
        .find(|resource| unsafe { resource.r#type() } == PHAssetResourceType::Photo)?;
    // SAFETY: a plain property.
    let name = unsafe { photo.originalFilename() }.to_string();
    Path::new(&name)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
}

impl PhotoLibrary for PhotoKitLibrary {
    fn list(&self) -> Result<Vec<LibraryItem>> {
        autoreleasepool(|_| {
            authorize()?;
            let oldest_first = NSSortDescriptor::sortDescriptorWithKey_ascending(
                Some(ns_string!("creationDate")),
                true,
            );
            // SAFETY: sorting assets by a documented key, then reading the
            // result on this thread only.
            let assets = unsafe {
                let options = PHFetchOptions::new();
                options.setSortDescriptors(Some(&NSArray::from_retained_slice(&[oldest_first])));
                PHAsset::fetchAssetsWithMediaType_options(PHAssetMediaType::Image, Some(&options))
            };
            let dates = NSDateFormatter::new();
            dates.setDateFormat(Some(ns_string!("yyyy-MM-dd HH.mm.ss")));
            // SAFETY: as above.
            let count = unsafe { assets.count() };
            let items = (0..count)
                .map(|index| {
                    autoreleasepool(|_| {
                        // SAFETY: `index` is below the count.
                        let asset = unsafe { assets.objectAtIndex(index) };
                        // SAFETY: plain properties.
                        let (id, taken) =
                            unsafe { (asset.localIdentifier(), asset.creationDate()) };
                        LibraryItem {
                            id: id.to_string(),
                            name: taken.map_or_else(
                                || "Undated picture".to_string(),
                                |date| dates.stringFromDate(&date).to_string(),
                            ),
                        }
                    })
                })
                .collect();
            Ok(items)
        })
    }

    fn preview(&self, item: &LibraryItem, cancel: &AtomicBool) -> Result<Option<DecodedFrame>> {
        check_cancelled(cancel)?;
        autoreleasepool(|_| {
            let asset = find(item)?;
            let frame = request_image(
                &asset,
                PREVIEW_EDGE,
                PHImageRequestOptionsDeliveryMode::FastFormat,
                false,
                cancel,
            )
            // A missing preview is no reason to give up on the picture.
            .unwrap_or(None);
            Ok(frame.map(|frame| DecodedFrame {
                is_preview: true,
                ..frame
            }))
        })
    }

    fn scaled(
        &self,
        item: &LibraryItem,
        target: DecodeTarget,
        cancel: &AtomicBool,
    ) -> Result<DecodedFrame> {
        check_cancelled(cancel)?;
        autoreleasepool(|_| {
            let asset = find(item)?;
            let (width, height) = pixel_size(&asset);
            let long = width.max(height);
            let wanted = match target {
                DecodeTarget::Fit(_) => {
                    (target.long_edge_for(width, height) as f32 / FIT_TARGET_FRACTION).ceil() as u32
                }
                _ => target.long_edge_for(width, height),
            };
            request_image(
                &asset,
                wanted.min(long),
                PHImageRequestOptionsDeliveryMode::HighQualityFormat,
                true,
                cancel,
            )?
            .ok_or_else(|| failed("Photos did not provide this picture"))
        })
    }

    fn original(&self, item: &LibraryItem, cancel: &AtomicBool) -> Result<Original> {
        check_cancelled(cancel)?;
        autoreleasepool(|_| {
            let asset = find(item)?;
            let bytes = request_data(&asset, cancel)?;
            let frame =
                imageio::decode_bytes(&bytes, Path::new(&item.name), DecodeTarget::Full, cancel)?;
            Ok(Original {
                frame,
                exif: exif_payload_from_bytes(&bytes),
                description: description::from_jpeg_bytes(&bytes),
                file_stem: original_stem(&asset).unwrap_or_else(|| item.name.clone()),
            })
        })
    }
}
