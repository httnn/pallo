use std::{
    cell::{Ref, RefCell, RefMut},
    ops::Deref,
    rc::Rc,
};

use rustc_hash::FxHashSet;

#[derive(Eq, Hash, PartialEq, Clone, Copy)]
pub struct ComputedId(usize);

#[derive(Eq, Hash, PartialEq, Clone, Copy)]
struct SignalId(usize);

impl SignalId {
    fn new(rt: &Rc<Runtime>) -> Self {
        let mut signals = rt.signals.borrow_mut();
        SignalId(if let Some(slot_idx) = rt.free_signal_slots.borrow_mut().pop() {
            signals[slot_idx] = Some(SignalData { dependents: Default::default() });
            slot_idx
        } else {
            let idx = signals.len();
            signals.push(Some(SignalData { dependents: Default::default() }));
            idx
        })
    }
}

struct SignalData {
    dependents: FxHashSet<ComputedId>,
}

struct ComputedData {
    dependencies: FxHashSet<SignalId>,
    dirty: bool,
}

impl ComputedData {
    fn new(rt: &Rc<Runtime>) -> ComputedId {
        let mut computeds = rt.computeds.borrow_mut();
        ComputedId(if let Some(slot_idx) = rt.free_computed_slots.borrow_mut().pop() {
            computeds[slot_idx] = Some(Self { dependencies: Default::default(), dirty: true });
            slot_idx
        } else {
            let idx = computeds.len();
            computeds.push(Some(Self { dependencies: Default::default(), dirty: true }));
            idx
        })
    }
}

#[derive(Default)]
pub struct Runtime {
    computeds: RefCell<Vec<Option<ComputedData>>>,
    signals: RefCell<Vec<Option<SignalData>>>,
    free_computed_slots: RefCell<Vec<usize>>,
    free_signal_slots: RefCell<Vec<usize>>,
    current_computed_id: RefCell<Option<ComputedId>>,
}

pub struct SignalCx {
    rt: Rc<Runtime>,
}

impl Default for SignalCx {
    fn default() -> Self {
        Self::new()
    }
}

impl SignalCx {
    pub fn new() -> Self {
        Self { rt: Default::default() }
    }

    pub fn signal<T: 'static>(&self, initial_value: T) -> Signal<T> {
        Signal::new(self.rt.clone(), initial_value)
    }

    pub fn signal_default<T: Default + 'static>(&self) -> Signal<T> {
        Signal::new(self.rt.clone(), Default::default())
    }

    pub fn computed<T: Clone + 'static>(&self, cb: impl Fn() -> T + 'static) -> Computed<T> {
        Computed::new(self.rt.clone(), cb)
    }

    pub fn computed_static<T: Clone + 'static>(&self, value: T) -> Computed<T> {
        Computed::new_static(value)
    }
}

pub enum Computed<T> {
    Dynamic { id: ComputedId, getter: Rc<dyn Fn() -> T>, rt: Rc<Runtime> },
    Static { value: T, has_supplied_once: RefCell<bool> },
}

impl<T: Default + Clone + 'static> Default for Computed<T> {
    fn default() -> Self {
        Computed::new_static(T::default())
    }
}

impl<T: Clone + 'static> From<T> for Computed<T> {
    fn from(value: T) -> Self {
        Self::new_static(value)
    }
}

impl<T: Clone + 'static> From<Signal<T>> for Computed<T> {
    fn from(value: Signal<T>) -> Self {
        value.as_computed()
    }
}

impl<T: Clone> Clone for Computed<T> {
    fn clone(&self) -> Self {
        match self {
            Computed::Dynamic { getter, rt, .. } => {
                let id = ComputedData::new(rt);
                Self::Dynamic { id, getter: getter.clone(), rt: rt.clone() }
            }
            Computed::Static { value, .. } => {
                Self::Static { value: value.clone(), has_supplied_once: RefCell::new(false) }
            }
        }
    }
}

impl<T> Computed<T> {
    fn runtime(&self) -> Option<&Rc<Runtime>> {
        match self {
            Computed::Dynamic { rt, .. } => Some(rt),
            Computed::Static { .. } => None,
        }
    }
}

impl<T: Clone + 'static> Computed<T> {
    fn new(rt: Rc<Runtime>, getter: impl Fn() -> T + 'static) -> Self {
        let id = ComputedData::new(&rt);
        Self::Dynamic { rt, getter: Rc::new(getter), id }
    }

    pub fn new_static(value: T) -> Self {
        Self::Static { value, has_supplied_once: RefCell::new(false) }
    }

    #[inline]
    pub fn get(&self) -> T {
        match self {
            Computed::Dynamic { getter, .. } => (getter)(),
            Computed::Static { value, .. } => value.clone(),
        }
    }

    pub fn map<O: Clone + 'static>(&self, mapper: impl Fn(T) -> O + 'static) -> Computed<O> {
        match self {
            Computed::Dynamic { getter, rt, .. } => {
                let getter = getter.clone();
                Computed::new(rt.clone(), move || (mapper)((getter)()))
            }
            Computed::Static { value, .. } => Computed::new_static((mapper)(value.clone())),
        }
    }

    pub fn next(&self) -> Option<T> {
        match self {
            Computed::Dynamic { id, rt, .. } => {
                let output = if rt.computeds.borrow()[id.0].as_ref().unwrap().dirty {
                    let prev_computed = {
                        let temp = &mut rt.computeds.borrow_mut()[id.0];
                        let computed = temp.as_mut().unwrap();
                        let mut signals = rt.signals.borrow_mut();
                        for signal_id in computed.dependencies.drain() {
                            if let Some(signal) = signals[signal_id.0].as_mut() {
                                signal.dependents.remove(id);
                            }
                        }
                        computed.dirty = false;

                        let mut current_computed = rt.current_computed_id.borrow_mut();
                        let prev_computed = *current_computed;
                        *current_computed = Some(*id);
                        prev_computed
                    };

                    let output = Some(self.get());

                    *rt.current_computed_id.borrow_mut() = prev_computed;

                    output
                } else {
                    None
                };

                output
            }
            Computed::Static { has_supplied_once, value } => {
                if !*has_supplied_once.borrow() {
                    *has_supplied_once.borrow_mut() = true;
                    Some(value.clone())
                } else {
                    None
                }
            }
        }
    }

    pub fn into_memo(self) -> Memo<T> {
        match &self {
            Computed::Dynamic { id, rt, .. } => {
                rt.computeds.borrow_mut()[id.0].as_mut().unwrap().dirty = true;
            }
            Computed::Static { has_supplied_once, .. } => *has_supplied_once.borrow_mut() = false,
        }
        Memo { computed: self, last_value: RefCell::new(None) }
    }
}

pub trait MapComputed<I, O> {
    fn map(self, mapper: impl Fn(I) -> O + 'static) -> Computed<O>;
}

impl<A: Clone + 'static, B: Clone + 'static, O: Clone + 'static> MapComputed<(A, B), O> for (Computed<A>, Computed<B>) {
    fn map(self, mapper: impl Fn((A, B)) -> O + 'static) -> Computed<O> {
        let (a, b) = self;
        let rt = a.runtime().or(b.runtime()).cloned();
        match rt {
            Some(rt) => Computed::new(rt, move || (mapper)((a.get(), b.get()))),
            None => Computed::new_static((mapper)((a.get(), b.get()))),
        }
    }
}

impl<A: Clone + 'static, B: Clone + 'static, C: Clone + 'static, O: Clone + 'static> MapComputed<(A, B, C), O>
    for (Computed<A>, Computed<B>, Computed<C>)
{
    fn map(self, mapper: impl Fn((A, B, C)) -> O + 'static) -> Computed<O> {
        let (a, b, c) = self;
        let rt = a.runtime().or(b.runtime()).or(c.runtime()).cloned();
        match rt {
            Some(rt) => Computed::new(rt, move || (mapper)((a.get(), b.get(), c.get()))),
            None => Computed::new_static((mapper)((a.get(), b.get(), c.get()))),
        }
    }
}

impl<T> Drop for Computed<T> {
    fn drop(&mut self) {
        if let Self::Dynamic { rt, id, .. } = self {
            let mut computeds = rt.computeds.borrow_mut();
            if let Some(data) = computeds[id.0].take() {
                let mut signals = rt.signals.borrow_mut();
                for signal_id in data.dependencies {
                    if let Some(signal) = signals[signal_id.0].as_mut() {
                        signal.dependents.remove(id);
                    }
                }
            }
            rt.free_computed_slots.borrow_mut().push(id.0);
        }
    }
}

pub struct Memo<T> {
    computed: Computed<T>,
    last_value: RefCell<Option<T>>,
}

impl<T: Clone> Clone for Memo<T> {
    fn clone(&self) -> Self {
        Self { computed: self.computed.clone(), last_value: RefCell::new(None) }
    }
}

impl<T: Clone + PartialEq + 'static> Memo<T> {
    pub fn next(&self) -> Option<T> {
        self.computed.next().and_then(|value| {
            let v = Some(value);
            let mut last_value = self.last_value.borrow_mut();
            if v != *last_value {
                last_value.clone_from(&v);
                v
            } else {
                None
            }
        })
    }

    pub fn get(&self) -> T {
        debug_assert!(self.computed.runtime().map_or(false, |rt| rt.current_computed_id.borrow().is_none()));
        self.get_ref().clone()
    }

    pub fn get_ref(&self) -> Ref<'_, T> {
        self.next();
        Ref::map(self.last_value.borrow(), |v| v.as_ref().unwrap())
    }
}

impl<T> Deref for Memo<T> {
    type Target = Computed<T>;

    fn deref(&self) -> &Self::Target {
        &self.computed
    }
}

impl<T: Clone + 'static> From<Memo<T>> for Computed<T> {
    fn from(val: Memo<T>) -> Self {
        val.computed
    }
}

pub struct Signal<T> {
    id: SignalId,
    value: Rc<RefCell<T>>,
    rt: Rc<Runtime>,
}

impl<T> Clone for Signal<T> {
    fn clone(&self) -> Self {
        Self { id: self.id, value: self.value.clone(), rt: self.rt.clone() }
    }
}

impl<T> Drop for Signal<T> {
    fn drop(&mut self) {
        if Rc::strong_count(&self.value) == 1 {
            self.rt.signals.borrow_mut()[self.id.0] = None;
            self.rt.free_signal_slots.borrow_mut().push(self.id.0);
        }
    }
}

impl<T: 'static> Signal<T> {
    fn new(rt: Rc<Runtime>, initial_value: T) -> Self {
        Self { id: SignalId::new(&rt), value: Rc::new(RefCell::new(initial_value)), rt }
    }

    pub fn set(&self, value: T) {
        self.mark_depending_computeds_dirty();
        *(*self.value).borrow_mut() = value;
    }

    pub fn mutate<R>(&self, mutator: impl FnOnce(RefMut<'_, T>) -> R) {
        self.mark_depending_computeds_dirty();
        (mutator)((*self.value).borrow_mut());
    }

    pub fn get_ref(&self) -> Ref<'_, T> {
        self.update_current_computed_dependencies();
        self.value.borrow()
    }

    pub fn get_ref_untracked(&self) -> Ref<'_, T> {
        self.value.borrow()
    }

    pub fn cx(&self) -> SignalCx {
        SignalCx { rt: self.rt.clone() }
    }

    fn mark_depending_computeds_dirty(&self) {
        let mut computeds = self.rt.computeds.borrow_mut();
        let signals = self.rt.signals.borrow();
        for computed_id in &signals[self.id.0].as_ref().unwrap().dependents {
            if let Some(c) = computeds[computed_id.0].as_mut() {
                c.dirty = true;
            }
        }
    }

    fn update_current_computed_dependencies(&self) {
        if let Some(id) = *self.rt.current_computed_id.borrow() {
            let mut computeds = self.rt.computeds.borrow_mut();
            let mut signals = self.rt.signals.borrow_mut();
            computeds[id.0].as_mut().unwrap().dependencies.insert(self.id);
            signals[self.id.0].as_mut().unwrap().dependents.insert(id);
        }
    }
}

impl<T: PartialEq + 'static> Signal<T> {
    pub fn set_if_changed(&self, value: T) -> bool {
        if *self.value.borrow() != value {
            self.mark_depending_computeds_dirty();
            *(*self.value).borrow_mut() = value;
            true
        } else {
            false
        }
    }
}

impl<T: Clone + 'static> Signal<T> {
    pub fn as_computed(&self) -> Computed<T> {
        let s = self.clone();
        Computed::new(self.rt.clone(), move || s.get())
    }

    pub fn map<O: Clone + 'static>(&self, mapper: impl Fn(T) -> O + 'static) -> Computed<O> {
        self.as_computed().map(mapper)
    }

    pub fn get(&self) -> T {
        self.update_current_computed_dependencies();
        self.value.borrow().clone()
    }

    pub fn get_untracked(&self) -> T {
        self.value.borrow().clone()
    }
}

#[cfg(test)]
mod test {
    use crate::{Computed, MapComputed, SignalCx};

    #[test]
    fn computed_returns_value_when_either_dependency_changes() {
        let cx = SignalCx::new();
        let a = cx.signal(1.0);
        let b = cx.signal(10.0);
        let eff = {
            let a = a.clone();
            let b = b.clone();
            cx.computed(move || a.get() * b.get())
        };
        assert_eq!(eff.next(), Some(10.0));
        assert_eq!(eff.next(), None);
        a.set(2.0);
        assert_eq!(eff.next(), Some(20.0));
        assert_eq!(eff.next(), None);
        b.set(2.0);
        assert_eq!(eff.next(), Some(4.0));
        assert_eq!(eff.next(), None);
    }

    #[test]
    fn computed_returns_new_value_only_once_after_many_dependencies_change() {
        let cx = SignalCx::new();
        let a = cx.signal(1.0);
        let b = cx.signal(10.0);
        let eff = {
            let a = a.clone();
            let b = b.clone();
            cx.computed(move || a.get() * b.get())
        };
        a.set(3.0);
        b.set(5.0);
        assert_eq!(eff.next(), Some(15.0));
        assert_eq!(eff.next(), None);
    }

    #[test]
    fn nested_computeds_update_as_expected() {
        let cx = SignalCx::new();
        let a = cx.signal(1.0);
        let b = cx.signal(10.0);
        let contains_a = {
            let a = a.clone();
            cx.computed(move || a.get() * 2.0)
        };
        let eff = {
            let contains_a = contains_a.clone();
            let b = b.clone();
            cx.computed(move || contains_a.get() + b.get())
        };
        assert_eq!(eff.next(), Some(12.0));
        assert_eq!(eff.next(), None);
        a.set(2.0);
        assert_eq!(eff.next(), Some(14.0));
        assert_eq!(eff.next(), None);
        b.set(2.0);
        assert_eq!(contains_a.next(), Some(4.0));
        assert_eq!(contains_a.next(), None);
        assert_eq!(eff.next(), Some(6.0));
        assert_eq!(eff.next(), None);
    }

    #[test]
    fn dropped_computed_slot_reuse_is_not_dirtied_by_old_dependencies() {
        let cx = SignalCx::new();
        let a = cx.signal(1);
        {
            let a = a.clone();
            let c = cx.computed(move || a.get());
            assert_eq!(c.next(), Some(1)); // registers a -> c
        } // c dropped, its slot is freed
        let b = cx.signal(2);
        let c2 = {
            let b = b.clone();
            cx.computed(move || b.get()) // reuses c's slot
        };
        assert_eq!(c2.next(), Some(2));
        a.set(5); // c2 never read `a`
        assert_eq!(c2.next(), None);
    }

    #[test]
    fn tuple_map_with_static_first_element_stays_reactive() {
        let cx = SignalCx::new();
        let s = cx.signal(1);
        let c = (Computed::from(10), s.as_computed()).map(|(a, b)| a + b);
        assert_eq!(c.next(), Some(11));
        s.set(5);
        assert_eq!(c.next(), Some(15));

        let c3 = (Computed::from(1), Computed::from(2), s.as_computed()).map(|(a, b, c)| a + b + c);
        assert_eq!(c3.next(), Some(8));
        s.set(10);
        assert_eq!(c3.next(), Some(13));
    }

    #[test]
    fn tuple_map_of_all_statics_is_static() {
        let c = (Computed::from(1), Computed::from(2)).map(|(a, b)| a + b);
        assert!(matches!(c, Computed::Static { .. }));
        assert_eq!(c.get(), 3);
    }
}
