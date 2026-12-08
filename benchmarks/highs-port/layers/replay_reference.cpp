#include <iostream>
#include "reference.hpp"

int main(int argc, char** argv) {
  if (argc != 3 && argc != 4) return 2;
  try {
    const std::string mode = argc == 4 ? argv[3] : "";
    if (mode == "--cold")
      layer_reference::replay_cold(argv[1], argv[2]);
    else if (mode.empty() || mode == "--mutate")
      layer_reference::replay(argv[1], argv[2], mode == "--mutate");
    else
      return 2;
    return 0;
  } catch (const std::exception& error) {
    std::cerr << error.what() << '\n';
    return 1;
  }
}
