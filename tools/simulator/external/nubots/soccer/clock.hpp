#pragma once
#include <nuclear>
#include <list>
#include <mutex>

// Replace only the wall-clock ChronoController. Keep NUClear's own Every,
// Delay, priority, task dispatch and Director arbitration. Timer registration
// is inline and can come from either worker.
struct SimulationClock : NUClear::Reactor {
  using Task = NUClear::dsl::operation::ChronoTask;
  std::mutex mutex;
  std::list<Task> timers;
  explicit SimulationClock(std::unique_ptr<NUClear::Environment> e) : Reactor(std::move(e)) {
    on<Trigger<Task>>().then([this](const Task &t) {
      std::lock_guard lock(mutex);
      timers.push_back(t);
    });
    using Remove = NUClear::dsl::operation::Unbind<Task>;
    on<Trigger<Remove>>().then([this](const Remove &r) {
      std::lock_guard lock(mutex);
      timers.remove_if([&](const Task &t) { return t.id == r.id; });
    });
  }
  void run_due() {
    const auto now = NUClear::clock::now();
    std::lock_guard lock(mutex);
    for (auto it = timers.begin(); it != timers.end();) {
      if (it->time <= now && !(*it)())
        it = timers.erase(it);
      else
        ++it;
    }
  }
};
