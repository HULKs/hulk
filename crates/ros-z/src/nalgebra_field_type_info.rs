use nalgebra::{
    Isometry2, Isometry3, Matrix2, Matrix3, Matrix4, Matrix6, Point2, Point3, Rotation2, Rotation3,
    Scalar, Translation2, Translation3, UnitComplex, UnitQuaternion, Vector2, Vector3, Vector4,
};
use ros_z_schema::{SchemaError, TypeDef};
use serde::{Serialize, de::DeserializeOwned};

use crate::{Message, MessageSchema, SchemaBuilder, SerdeCdrCodec};

macro_rules! impl_message {
    ($shape:ident) => {
        impl<T: Scalar + Message + Serialize + DeserializeOwned> Message for $shape<T> {
            type Codec = SerdeCdrCodec<Self>;

            fn type_name() -> String {
                format!("nalgebra::{}<{}>", stringify!($shape), T::type_name())
            }
        }
    };
}

macro_rules! impl_fixed_sequence_message {
    ($shape:ident, $len:literal) => {
        impl_message!($shape);

        impl<T: Scalar + MessageSchema> MessageSchema for $shape<T> {
            fn build_schema(builder: &mut SchemaBuilder) -> Result<TypeDef, SchemaError> {
                <[T; $len]>::build_schema(builder)
            }
        }
    };
}

impl_fixed_sequence_message!(Vector2, 2);
impl_fixed_sequence_message!(Vector3, 3);
impl_fixed_sequence_message!(Vector4, 4);
impl_fixed_sequence_message!(Point2, 2);
impl_fixed_sequence_message!(Point3, 3);
impl_fixed_sequence_message!(Translation2, 2);
impl_fixed_sequence_message!(Translation3, 3);
impl_fixed_sequence_message!(Matrix2, 4);
impl_fixed_sequence_message!(Matrix3, 9);
impl_fixed_sequence_message!(Matrix4, 16);
impl_fixed_sequence_message!(Matrix6, 36);
impl_fixed_sequence_message!(Rotation2, 4);
impl_fixed_sequence_message!(Rotation3, 9);
impl_fixed_sequence_message!(UnitComplex, 2);
impl_fixed_sequence_message!(UnitQuaternion, 4);

macro_rules! impl_isometry_message {
    ($shape:ident, $rotation:ident, $translation:ident) => {
        impl_message!($shape);

        impl<T: Scalar + Message + Serialize + DeserializeOwned> MessageSchema for $shape<T> {
            fn build_schema(builder: &mut SchemaBuilder) -> Result<TypeDef, SchemaError> {
                builder.define_message_struct::<Self>(|fields| {
                    fields.field::<$rotation<T>>("rotation")?;
                    fields.field::<$translation<T>>("translation")?;
                    Ok(())
                })
            }
        }
    };
}

impl_isometry_message!(Isometry2, UnitComplex, Translation2);
impl_isometry_message!(Isometry3, UnitQuaternion, Translation3);
