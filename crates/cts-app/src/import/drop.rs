//! Drag payloads of the import flow, and files dropped onto the media panel.
//!
//! Files (from the browser or a file manager) travel as `gdk::FileList`; an item of the project's media list
//! travels as [`MediaDrag`]. The timeline's drop target accepts both types, with the COPY action.

use std::path::PathBuf;

use cts_core::id::MediaId;
use gtk::prelude::*;
use gtk::{gdk, gio, glib, graphene};

use crate::app::{App, AppAction};

/// One item of the project's media list being dragged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, glib::Boxed)]
#[boxed_type(name = "CtsMediaDrag")]
pub struct MediaDrag(pub MediaId);

fn import_of(files: &[gio::File]) -> Option<AppAction> {
    // Places without a local path (a phone over MTP, a web link) can't be read.
    let paths: Vec<PathBuf> = files.iter().filter_map(FileExt::path).collect();
    (!paths.is_empty()).then_some(AppAction::Import {
        paths,
        place_at: None,
    })
}

/// Takes files dropped on `panel`. Drags from inside the app only count on `list`, so that letting go of a
/// browser row over the browser does not import it.
pub fn install(app: &App, panel: &gtk::Box, list: &gtk::Box) {
    let target = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
    let (app, list, inside) = (app.clone(), list.clone(), panel.clone());
    target.connect_drop(move |target, value, x, y| {
        let local = target.current_drop().is_some_and(|d| d.drag().is_some());
        if local {
            let point = graphene::Point::new(x as f32, y as f32);
            let on_list = list.is_visible()
                && list
                    .compute_bounds(&inside)
                    .is_some_and(|bounds| bounds.contains_point(&point));
            if !on_list {
                return false;
            }
        }
        let Ok(files) = value.get::<gdk::FileList>() else {
            return false;
        };
        let Some(action) = import_of(&files.files()) else {
            return false;
        };
        app.dispatch(action);
        true
    });
    panel.add_controller(target);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropped_files_become_one_import() {
        let files = [
            gio::File::for_path("/a/one.mp4"),
            gio::File::for_uri("https://example.org/two.mp4"),
        ];
        assert_eq!(
            import_of(&files),
            Some(AppAction::Import {
                paths: vec![PathBuf::from("/a/one.mp4")],
                place_at: None
            })
        );
        assert_eq!(import_of(&files[1..]), None);
    }
}
