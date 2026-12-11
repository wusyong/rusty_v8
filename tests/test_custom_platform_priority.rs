// machopo: the priority of the task runner V8 posts a foreground task to
// reaches `PlatformImpl::post_prioritized_task`. A test of its own (a process
// has one platform); `test_custom_platform.rs`, which does not override it,
// shows its default handing each task to the `post_*task` methods.

use std::sync::Arc;
use std::sync::Mutex;

#[derive(Default)]
struct Seen(Mutex<Vec<(v8::TaskPriority, bool, bool)>>);

struct PriorityPlatform(Arc<Seen>);

impl v8::PlatformImpl for PriorityPlatform {
  fn post_prioritized_task(
    &self,
    _isolate_ptr: *mut std::ffi::c_void,
    _task: v8::Task,
    priority: v8::TaskPriority,
    nestable: bool,
    delay_in_seconds: Option<f64>,
  ) {
    // The task is dropped unrun, as the other test's are.
    self.0.0.lock().unwrap().push((
      priority,
      nestable,
      delay_in_seconds.is_some(),
    ));
  }

  // With the one above overridden, none of these is called.
  fn post_task(&self, _: *mut std::ffi::c_void, _: v8::Task) {
    panic!("post_task called past post_prioritized_task");
  }

  fn post_non_nestable_task(&self, _: *mut std::ffi::c_void, _: v8::Task) {
    panic!("post_non_nestable_task called past post_prioritized_task");
  }

  fn post_delayed_task(&self, _: *mut std::ffi::c_void, _: v8::Task, _: f64) {
    panic!("post_delayed_task called past post_prioritized_task");
  }

  fn post_non_nestable_delayed_task(
    &self,
    _: *mut std::ffi::c_void,
    _: v8::Task,
    _: f64,
  ) {
    panic!("post_non_nestable_delayed_task called past post_prioritized_task");
  }
}

fn run(scope: &mut v8::PinScope, source: &str) {
  let source = v8::String::new(scope, source).unwrap();
  let script = v8::Script::compile(scope, source, None).unwrap();
  script.run(scope).unwrap();
}

#[test]
fn custom_platform_is_told_each_tasks_priority() {
  let seen = Arc::new(Seen::default());
  v8::V8::initialize_platform(
    v8::new_custom_platform(0, false, true, PriorityPlatform(seen.clone()))
      .make_shared(),
  );
  v8::V8::initialize();

  {
    let isolate = &mut v8::Isolate::new(Default::default());
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    // A runner asked for with no priority is the most urgent's:
    // `Atomics.waitAsync`'s notification is posted to one.
    run(
      scope,
      r#"
      const i32a = new Int32Array(new SharedArrayBuffer(16));
      Atomics.waitAsync(i32a, 0, 0);
      Atomics.notify(i32a, 0, 1);
    "#,
    );
    // The young generation filling up: V8 posts the scavenge it would
    // rather do in a task (`MinorGCJob`) to the lower-priority runner.
    run(
      scope,
      r#"
      let kept;
      for (let i = 0; i < 400000; i++) kept = [i, {}, "x" + i];
    "#,
    );
    // V8's threads may post too.
    std::thread::sleep(std::time::Duration::from_millis(100));
  }

  let seen = seen.0.lock().unwrap().clone();
  assert!(
    seen
      .iter()
      .any(|&(priority, ..)| priority == v8::TaskPriority::UserBlocking),
    "no task of the default runner's: {seen:?}"
  );
  assert!(
    seen.iter().any(|&(priority, nestable, delayed)| {
      priority == v8::TaskPriority::UserVisible && !nestable && !delayed
    }),
    "no scavenge task of the lower-priority runner's: {seen:?}"
  );

  unsafe { v8::V8::dispose() };
  v8::V8::dispose_platform();
}
