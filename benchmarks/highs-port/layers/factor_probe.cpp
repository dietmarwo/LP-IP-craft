#include <iostream>
#include <vector>

#include "factor_tape.hpp"

int main() {
  int cases;
  if (!(std::cin >> cases)) return 2;
  layer_reference::trace = stdout;
  for (int test = 0; test < cases; ++test) {
    HighsInt n, entries;
    std::cin >> n >> entries;
    std::vector<HighsInt> basics(n), start(n + 1), index(entries);
    std::vector<double> value(entries);
    for (auto& x : basics) std::cin >> x;
    for (auto& x : start) std::cin >> x;
    for (auto& x : index) std::cin >> x;
    for (auto& x : value) std::cin >> x;
    if (!std::cin) return 2;
    HFactor factor;
    factor.setup(n, n, start.data(), index.data(), value.data(), basics.data());
    if (factor.build(nullptr)) return 3;
    for (double density : {0.0, 1.0}) {
      HVector a, b;
      a.setup(n);
      b.setup(n);
      a.count = 1;
      a.index[0] = test % n;
      a.array[a.index[0]] = 0.5;
      a.packFlag = true;
      b.count = -1;
      for (HighsInt j = 0; j < n; ++j) b.array[j] = 0.25 * (j % 7 - 3);
      factor.ftranCall(a, density, nullptr);
      factor.btranCall(b, density, nullptr);
    }
  }
}
