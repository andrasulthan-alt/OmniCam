# OmniCam uses no reflection of its own; AndroidX/CameraX/Compose ship their own consumer rules.
# Silence warnings for compile-only annotation packages referenced by libraries.
-dontwarn com.google.errorprone.annotations.**
-dontwarn javax.annotation.**
-dontwarn org.jetbrains.annotations.**

# The Rust core calls back into nothing, but its JNI entry points must keep their names
-keepclasseswithmembernames class app.omnicam.core.Native { native <methods>; }

# Smaller app code: short class names in one package, and R8 may widen access to inline more
-repackageclasses ''
-allowaccessmodification
