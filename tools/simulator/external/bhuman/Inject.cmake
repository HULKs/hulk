set(K1_ADAPTER "${CMAKE_CURRENT_LIST_DIR}")
add_subdirectory("${K1_ADAPTER}/../booster" "${CMAKE_CURRENT_BINARY_DIR}/sdk")
cmake_language(DEFER CALL include "${K1_ADAPTER}/adapter.cmake")
