# ONNX Runtime's native code looks its Java classes, fields and constructors up by name.
-keep class ai.onnxruntime.** { *; }
-dontwarn ai.onnxruntime.**
