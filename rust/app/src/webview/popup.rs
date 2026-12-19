// AppKit menus have their own window above both GPUI and native browser views.
// Never enter AppKit's tracking loop while GPUI is holding the workspace borrow.
use super::*;
use objc2::DefinedClass;

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TurtwigPopupTarget"]
    #[ivars = Cell<Option<usize>>]
    struct Target;

    unsafe impl NSObjectProtocol for Target {}

    impl Target {
        #[unsafe(method(choose:))]
        fn choose(&self, item: &AnyObject) {
            let tag: isize = unsafe { msg_send![item, tag] };
            self.ivars().set(usize::try_from(tag).ok());
        }
    }
);

pub(crate) struct Row {
    pub label: String,
    pub checked: bool,
    pub disabled: bool,
}

fn build(rows: &[Row], mtm: MainThreadMarker) -> (Retained<AnyObject>, Retained<Target>) {
    unsafe {
        let target: Retained<Target> =
            msg_send![super(Target::alloc(mtm).set_ivars(Cell::new(None))), init];
        let menu: Retained<AnyObject> = msg_send![class!(NSMenu), new];
        let _: () = msg_send![&*menu, setAutoenablesItems: false];
        for (index, row) in rows.iter().enumerate() {
            let item: Allocated<AnyObject> = msg_send![class!(NSMenuItem), alloc];
            let item: Retained<AnyObject> = msg_send![item, initWithTitle: &*NSString::from_str(&row.label),
                action: objc2::sel!(choose:), keyEquivalent: &*NSString::from_str("")];
            let _: () = msg_send![&*item, setTarget: &*target];
            let _: () = msg_send![&*item, setTag: index as isize];
            let _: () = msg_send![&*item, setState: isize::from(row.checked)];
            let _: () = msg_send![&*item, setEnabled: !row.disabled];
            let _: () = msg_send![&*menu, addItem: &*item];
        }
        (menu, target)
    }
}

pub(crate) fn open(
    window: &Window,
    at: Point<Pixels>,
    rows: &[Row],
) -> Option<flume::Receiver<usize>> {
    let mtm = MainThreadMarker::new()?;
    let host = unsafe { Retained::retain(host_view(window)?)? };
    let (menu, target) = build(rows, mtm);
    let (send, receive) = flume::bounded(1);
    let block = RcBlock::new(move || unsafe {
        let parent: *mut AnyObject = msg_send![&*host, window];
        if parent.is_null() {
            return;
        }
        let bounds: CGRect = msg_send![&*host, bounds];
        let flipped: bool = msg_send![&*host, isFlipped];
        let size: CGSize = msg_send![&*menu, size];
        let x = f32::from(at.x) as f64;
        let y = f32::from(at.y) as f64 + 3.;
        let point = CGPoint::new(
            x.min(bounds.size.width - size.width - 8.).max(0.),
            if flipped { y } else { bounds.size.height - y },
        );
        let _: bool = msg_send![&*menu, popUpMenuPositioningItem: std::ptr::null::<AnyObject>(), atLocation: point, inView: &*host];
        if let Some(index) = target.ivars().get() {
            let _ = send.try_send(index);
        }
    });
    unsafe {
        let queue: *mut AnyObject = msg_send![class!(NSOperationQueue), mainQueue];
        let _: () = msg_send![queue, addOperationWithBlock: &*block];
    }
    Some(receive)
}

#[cfg(debug_assertions)]
pub(super) fn check(mtm: MainThreadMarker) -> Result<(), String> {
    let rows = [
        Row {
            label: "Full".into(),
            checked: true,
            disabled: false,
        },
        Row {
            label: "Mobile".into(),
            checked: false,
            disabled: false,
        },
    ];
    let (menu, target) = build(&rows, mtm);
    unsafe {
        let first: *mut AnyObject = msg_send![&*menu, itemAtIndex: 0isize];
        let state: isize = msg_send![first, state];
        if state != 1 || target.ivars().get().is_some() {
            return Err("Incorrect native menu state".into());
        }
        let _: () = msg_send![&*menu, performActionForItemAtIndex: 1isize];
    }
    if target.ivars().get() != Some(1) {
        return Err("Native menu selection failed".into());
    }
    Ok(())
}
