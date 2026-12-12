//! Two Embassy priorities: foreground polling and non-nested ARM7 IRQs.
use crate::application::{BootResources, capture_task, run};
use core::{future::Future, mem::MaybeUninit, ptr};
use embassy_executor::{
    Spawner,
    raw::{Executor, TaskStorage},
};

mod irq;
pub(super) use irq::{disable, enable};

struct Arm7;
critical_section::set_impl!(Arm7);

impl embassy_executor::pender::Pender for Arm7 {
    fn pend(context: *mut ()) {
        // The foreground always polls. IRQ wakes must schedule a later pass,
        // even when the current poll itself produced the wake.
        if !context.is_null() {
            irq::pend();
        }
    }
}
embassy_executor::pender_impl!(Arm7);

unsafe impl critical_section::Impl for Arm7 {
    unsafe fn acquire() -> u32 {
        unsafe extern "C" {
            fn arm7_mask_interrupts() -> u32;
        }
        unsafe { arm7_mask_interrupts() }
    }
    unsafe fn release(saved: u32) {
        unsafe extern "C" {
            fn arm7_restore_interrupts(saved: u32);
        }
        unsafe { arm7_restore_interrupts(saved) }
    }
}

// The async function's future is anonymous. Size its storage from the actual
// function (including Embassy's task header), not an arbitrary task arena.
const fn task_words<A, F: Future + 'static>(_: fn(A) -> F) -> usize {
    size_of::<TaskStorage<F>>().div_ceil(size_of::<u64>())
}

#[repr(transparent)]
struct InitialTask<const N: usize>([MaybeUninit<u64>; N]);

impl<const N: usize> InitialTask<N> {
    fn spawn<F: Future + 'static>(&'static mut self, spawner: Spawner, future: impl FnOnce() -> F) {
        const {
            assert!(size_of::<TaskStorage<F>>() <= size_of::<Self>());
            assert!(align_of::<TaskStorage<F>>() <= align_of::<Self>());
        }
        // The exclusive static borrow is consumed here. Every byte of this
        // suitably aligned slot is uninitialized storage until the write.
        let slot = unsafe { &mut *self.0.as_mut_ptr().cast::<MaybeUninit<TaskStorage<F>>>() };
        let task = slot.write(TaskStorage::new());
        match task.spawn(future) {
            Ok(token) => spawner.spawn(token),
            // A freshly initialized, unpublished slot cannot already be busy.
            // Refuse to link if the optimizer cannot prove that for this target.
            Err(embassy_executor::SpawnError::Busy) => {
                unsafe extern "C" {
                    fn ERROR_initial_task_was_not_proven_fresh() -> !;
                }
                unsafe { ERROR_initial_task_was_not_proven_fresh() }
            }
        }
    }
}

pub(super) struct BootExecutor {
    executor: MaybeUninit<Executor>,
    task: InitialTask<{ task_words(run) }>,
    capture: InitialTask<{ task_words(capture_task) }>,
}

impl BootExecutor {
    pub(super) const EMPTY: Self = Self {
        executor: MaybeUninit::uninit(),
        task: InitialTask([MaybeUninit::uninit(); _]),
        capture: InitialTask([MaybeUninit::uninit(); _]),
    };

    pub(super) fn start(&'static mut self, resources: BootResources) -> ! {
        // Reset owns BootExecutor once, with IRQs masked. No spawner
        // crosses the priority boundary.
        let spawner = unsafe { irq::start() };
        self.capture.spawn(spawner, || capture_task(()));
        let executor = self.executor.write(Executor::new(ptr::null_mut()));
        self.task.spawn(executor.spawner(), || run(resources));
        loop {
            // Only this loop polls the foreground executor.
            unsafe { executor.poll() }
        }
    }
}
