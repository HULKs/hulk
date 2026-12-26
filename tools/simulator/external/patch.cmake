# The adapters compile copies of selected upstream files in their build trees.
# Fail during configuration if a required edit no longer applies.
function(k1_replace variable expected replacement)
  string(FIND "${${variable}}" "${expected}" position)
  if(position EQUAL -1)
    message(FATAL_ERROR "K1 adapter cannot find '${expected}' in ${variable}. Check the pinned source.")
  endif()
  string(REPLACE "${expected}" "${replacement}" result "${${variable}}")
  set("${variable}" "${result}" PARENT_SCOPE)
endfunction()
