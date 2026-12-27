# JNI exports encode this exact Java class name, despite flavor application ID suffixes.
-keep,includedescriptorclasses class app.maimai.qr.NativeBridge {
    native <methods>;
}

# Rust calls these upcalls by descriptor. Their names are not inferred by R8.
-keep class app.maimai.qr.NativeHost {
    public void onNativeEvent(java.lang.String, java.lang.String, byte[]);
    public byte[] loadNativeData(int);
    public boolean saveNativeData(int, byte[]);
    public boolean runNativeStorageDiagnostics();
}
