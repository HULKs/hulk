# The upstream provider is embedded in NUClear reaction lambdas. Compile the
# motion and hardware portions verbatim from a pinned, clean source tree.
function(extract name source ranges)
  set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS "${source}")
  execute_process(COMMAND sed -n "${ranges}" "${source}"
    OUTPUT_FILE "${CMAKE_CURRENT_BINARY_DIR}/${name}.inc" COMMAND_ERROR_IS_FATAL ANY)
endfunction()

set(skill "${NUBOTS}/module/skill/SimK1Walk/src/SimK1Walk")
set(io "${NUBOTS}/module/platform/Booster/HardwareIO/src/HardwareIO.cpp")
extract(fields "${skill}.hpp" "27,28p;33,93p")
extract(helpers "${skill}.cpp" "44,78p")
extract(settings "${skill}.cpp" "86,91p;96,105p")
# Measured period, observation, inference, phase update and joint targets.
extract(walk "${skill}.cpp" "202,211p;218,284p;299,347p")
extract(channels "${io}" "70,72p;91,92p")
extract(servo "${io}" "39,45p")
extract(sensors "${io}" "336,387p")
extract(motors "${io}" "188,204p")

add_executable(k1-walk "${CMAKE_CURRENT_LIST_DIR}/walk.cpp" "${NUBOTS}/shared/utility/onnx/ONNXRuntime.cpp")
target_include_directories(k1-walk PRIVATE "${CMAKE_CURRENT_LIST_DIR}" "${CMAKE_CURRENT_BINARY_DIR}" "${NUBOTS}/shared")
target_link_libraries(k1-walk PRIVATE k1-booster Eigen3::Eigen yaml-cpp::yaml-cpp onnxruntime::onnxruntime)
