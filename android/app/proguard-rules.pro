# ProGuard / R8 rules for ASAP-PDF
-keep class com.asappdf.scanner.MainActivity { *; }
-keepclasseswithmembernames class * {
    native <methods>;
}
-keep class androidx.core.content.FileProvider { *; }
