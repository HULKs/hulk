#include "clock.hpp"
#include <iostream>
#include <thread>
using namespace std::chrono_literals;
struct Probe : NUClear::Reactor {
  struct Sample {};
  struct Done {};
  struct Director {
    static constexpr int concurrency = 1;
  };
  struct Alarm {};
  int ticks = 0, samples = 0, calls = 0, completed = 0, alarm = 0;
  bool passed = false;
  Probe(std::unique_ptr<NUClear::Environment> e, SimulationClock &timer, int rate)
      : Reactor(std::move(e)) {
    on<Trigger<Sample>>().then([this] { ++samples; });
    on<Every<20, std::chrono::milliseconds>>().then([this] {
      ++calls;
      emit(std::make_unique<Done>());
    });
    on<Trigger<Done>, Pool<Director>>().then([this] { ++completed; });
    on<Trigger<Alarm>>().then([this] { alarm = ticks; });
    on<Idle<>>().then([this, &timer, rate] {
      if (ticks == 0)
        emit<Scope::DELAY>(std::make_unique<Alarm>(), 51ms);
      if (ticks == 30)
        std::this_thread::sleep_for(40ms);
      if (samples != ticks || calls != ticks / 10 || calls != completed ||
          NUClear::clock::now().time_since_epoch() != 2ms * ticks ||
          alarm != (ticks >= 26 ? 26 : 0)) {
        std::cerr << "timer failure at " << ticks << " samples " << samples << " calls " << calls
                  << " done " << completed << " alarm " << alarm << "\n";
        powerplant.shutdown();
        return;
      }
      if (ticks == 100) {
        passed = true;
        powerplant.shutdown();
        return;
      }
      std::this_thread::sleep_for(2000us / rate);
      NUClear::clock::set_clock(NUClear::clock::time_point(2ms * ++ticks), 0);
      emit(std::make_unique<Sample>());
      timer.run_due();
    });
  }
};
int main(int argc, char **argv) {
  NUClear::clock::set_clock({}, 0);
  NUClear::Configuration config;
  config.default_pool_concurrency = 1;
  NUClear::PowerPlant plant(config);
  auto &timer = plant.install<SimulationClock>();
  auto &probe = plant.install<Probe>(timer, argc > 1 ? std::stoi(argv[1]) : 1);
  plant.start();
  return probe.passed ? 0 : 1;
}
