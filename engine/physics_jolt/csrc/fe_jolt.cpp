// fe_physics_jolt: the C layer over Jolt Physics. See fe_jolt.h.
#include "fe_jolt.h"

#include <Jolt/Jolt.h>

#include <Jolt/Core/Factory.h>
#include <Jolt/Core/FixedSizeFreeList.h>
#include <Jolt/Core/JobSystemWithBarrier.h>
#include <Jolt/Core/TempAllocator.h>
#include <Jolt/Physics/Body/BodyCreationSettings.h>
#include <Jolt/Physics/Body/BodyFilter.h>
#include <Jolt/Physics/Body/BodyLock.h>
#include <Jolt/Physics/Collision/CastResult.h>
#include <Jolt/Physics/Collision/CollideShape.h>
#include <Jolt/Physics/Collision/CollisionCollectorImpl.h>
#include <Jolt/Physics/Collision/NarrowPhaseQuery.h>
#include <Jolt/Physics/Collision/RayCast.h>
#include <Jolt/Physics/Collision/Shape/BoxShape.h>
#include <Jolt/Physics/Collision/Shape/CapsuleShape.h>
#include <Jolt/Physics/Collision/Shape/ConvexHullShape.h>
#include <Jolt/Physics/Collision/Shape/SphereShape.h>
#include <Jolt/Physics/Collision/ShapeCast.h>
#include <Jolt/Physics/PhysicsSettings.h>
#include <Jolt/Physics/PhysicsSystem.h>
#include <Jolt/Physics/StateRecorderImpl.h>
#include <Jolt/RegisterTypes.h>

#include <algorithm>
#include <atomic>
#include <cstring>
#include <cstdarg>
#include <cstdio>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

using namespace JPH;

namespace
{
// Two object layers: static bodies, and everything that moves. Static never meets static.
constexpr ObjectLayer kStatic = 0;
constexpr ObjectLayer kMoving = 1;
constexpr BroadPhaseLayer kBpStatic( 0 );
constexpr BroadPhaseLayer kBpMoving( 1 );
constexpr uint32_t kStateMagic = 0x314a4546; // "FEJ1"

class BroadPhaseLayers final : public BroadPhaseLayerInterface
{
public:
	uint GetNumBroadPhaseLayers() const override
	{
		return 2;
	}
	BroadPhaseLayer GetBroadPhaseLayer( ObjectLayer layer ) const override
	{
		return layer == kStatic ? kBpStatic : kBpMoving;
	}
#if defined( JPH_EXTERNAL_PROFILE ) || defined( JPH_PROFILE_ENABLED )
	const char* GetBroadPhaseLayerName( BroadPhaseLayer layer ) const override
	{
		return layer == kBpStatic ? "static" : "moving";
	}
#endif
};

class ObjectVsBroadPhase final : public ObjectVsBroadPhaseLayerFilter
{
public:
	bool ShouldCollide( ObjectLayer layer, BroadPhaseLayer bp ) const override
	{
		return layer == kMoving || bp == kBpMoving;
	}
};

class ObjectPairs final : public ObjectLayerPairFilter
{
public:
	bool ShouldCollide( ObjectLayer a, ObjectLayer b ) const override
	{
		return a == kMoving || b == kMoving;
	}
};

void TraceImpl( const char* fmt, ... )
{
	va_list args;
	va_start( args, fmt );
	vfprintf( stderr, fmt, args );
	va_end( args );
	fputc( '\n', stderr );
}

#ifdef JPH_ENABLE_ASSERTS
bool AssertFailedImpl( const char* expr, const char* message, const char* file, uint line )
{
	fprintf( stderr, "Jolt assert failed: %s:%u: (%s) %s\n", file, line, expr, message != nullptr ? message : "" );
	fflush( stderr );
	return true; // break: a failed assert stops the process
}
#endif

std::once_flag gInit;

void InitJolt()
{
	std::call_once( gInit, [] {
		Trace = TraceImpl;
		JPH_IF_ENABLE_ASSERTS( AssertFailed = AssertFailedImpl; )
		RegisterDefaultAllocator();
		Factory::sInstance = new Factory();
		RegisterTypes();
	} );
}

// Jolt's jobs on the host's job system: each queued job goes to the host's enqueue callback, which
// runs fe_jolt_run_job once on one of its threads. Barriers come from JobSystemWithBarrier, whose
// Wait also runs a barrier's jobs on the waiting thread (a job runs once whoever gets it first).
class HostJobSystem final : public JobSystemWithBarrier
{
public:
	HostJobSystem( FeJoltEnqueueFn* enqueue, void* user, uint32_t maxConcurrency )
		: JobSystemWithBarrier( cMaxPhysicsBarriers ), mEnqueue( enqueue ), mUser( user ),
		  mMaxConcurrency( (int)std::max<uint32_t>( maxConcurrency, 1 ) )
	{
		mJobs.Init( cMaxPhysicsJobs, cMaxPhysicsJobs );
	}

	~HostJobSystem() override
	{
		// A job's thread can still be inside Release() after the step's barrier let go.
		while ( mInFlight.load( std::memory_order_acquire ) != 0 )
		{
			std::this_thread::yield();
		}
	}

	int GetMaxConcurrency() const override
	{
		return mMaxConcurrency;
	}

	JobHandle CreateJob( const char* name, ColorArg color, const JobFunction& function, uint32 dependencies ) override
	{
		uint32 index = mJobs.ConstructObject( name, color, this, function, dependencies );
		JPH_ASSERT( index != Jobs::cInvalidObjectIndex );
		Job* job = &mJobs.Get( index );
		JobHandle handle( job ); // keeps a reference: the job may finish as soon as it is queued
		if ( dependencies == 0 )
		{
			QueueJob( job );
		}
		return handle;
	}

	void CreateJobs( const char* name, ColorArg color, const JobFunction& function, JobHandle* outJobs, uint32 count,
					 uint32 dependencies ) override
	{
		for ( uint32 i = 0; i < count; ++i )
		{
			outJobs[i] = CreateJob( name, color, function, dependencies );
		}
	}

	static void Run( void* system, void* job )
	{
		HostJobSystem* self = static_cast<HostJobSystem*>( system );
		Job* j = static_cast<Job*>( job );
		j->Execute();
		j->Release();
		self->mInFlight.fetch_sub( 1, std::memory_order_release );
	}

protected:
	void QueueJob( Job* job ) override
	{
		job->AddRef(); // released by Run
		mInFlight.fetch_add( 1, std::memory_order_relaxed );
		mEnqueue( mUser, this, job );
	}

	void QueueJobs( Job** jobs, uint count ) override
	{
		for ( uint i = 0; i < count; ++i )
		{
			QueueJob( jobs[i] );
		}
	}

	void FreeJob( Job* job ) override
	{
		mJobs.DestructObject( job );
	}

private:
	using Jobs = FixedSizeFreeList<Job>;
	Jobs mJobs;
	FeJoltEnqueueFn* mEnqueue;
	void* mUser;
	int mMaxConcurrency;
	std::atomic<uint32_t> mInFlight{ 0 };
};

// No host job system: jobs run on the stepping thread as they are queued.
class InlineJobSystem final : public JobSystemWithBarrier
{
public:
	InlineJobSystem() : JobSystemWithBarrier( cMaxPhysicsBarriers )
	{
		mJobs.Init( cMaxPhysicsJobs, cMaxPhysicsJobs );
	}

	int GetMaxConcurrency() const override
	{
		return 1;
	}

	JobHandle CreateJob( const char* name, ColorArg color, const JobFunction& function, uint32 dependencies ) override
	{
		uint32 index = mJobs.ConstructObject( name, color, this, function, dependencies );
		JPH_ASSERT( index != Jobs::cInvalidObjectIndex );
		Job* job = &mJobs.Get( index );
		JobHandle handle( job );
		if ( dependencies == 0 )
		{
			QueueJob( job );
		}
		return handle;
	}

	void CreateJobs( const char* name, ColorArg color, const JobFunction& function, JobHandle* outJobs, uint32 count,
					 uint32 dependencies ) override
	{
		for ( uint32 i = 0; i < count; ++i )
		{
			outJobs[i] = CreateJob( name, color, function, dependencies );
		}
	}

protected:
	void QueueJob( Job* job ) override
	{
		job->Execute();
	}

	void QueueJobs( Job** jobs, uint count ) override
	{
		for ( uint i = 0; i < count; ++i )
		{
			QueueJob( jobs[i] );
		}
	}

	void FreeJob( Job* job ) override
	{
		mJobs.DestructObject( job );
	}

private:
	using Jobs = FixedSizeFreeList<Job>;
	Jobs mJobs;
};

// Saves or restores the listed bodies and the contacts that touch them.
class BodySetFilter final : public StateRecorderFilter
{
public:
	BodySetFilter( const uint32_t* bodies, size_t count ) : mBodies( bodies, bodies + count )
	{
		std::sort( mBodies.begin(), mBodies.end() );
	}

	bool ShouldSaveBody( const Body& body ) const override
	{
		return Has( body.GetID() );
	}

	bool ShouldSaveContact( const BodyID& a, const BodyID& b ) const override
	{
		return Has( a ) || Has( b );
	}

	bool ShouldRestoreContact( const BodyID& a, const BodyID& b ) const override
	{
		return Has( a ) || Has( b );
	}

private:
	bool Has( const BodyID& id ) const
	{
		return std::binary_search( mBodies.begin(), mBodies.end(), id.GetIndexAndSequenceNumber() );
	}

	std::vector<uint32_t> mBodies;
};

inline RVec3 ToRVec3( const double v[3] )
{
	return RVec3( v[0], v[1], v[2] );
}

inline Vec3 ToVec3( const float v[3] )
{
	return Vec3( v[0], v[1], v[2] );
}

inline Quat ToQuat( const float q[4] )
{
	return Quat( q[0], q[1], q[2], q[3] ).Normalized();
}

inline void Store( RVec3Arg v, double out[3] )
{
	out[0] = (double)v.GetX();
	out[1] = (double)v.GetY();
	out[2] = (double)v.GetZ();
}

inline void Store( Vec3Arg v, float out[3] )
{
	out[0] = v.GetX();
	out[1] = v.GetY();
	out[2] = v.GetZ();
}

inline const Shape* ToShape( const FeJoltShape* shape )
{
	return reinterpret_cast<const Shape*>( shape );
}

inline FeJoltShape* FromShape( const Shape* shape )
{
	shape->AddRef();
	return reinterpret_cast<FeJoltShape*>( const_cast<Shape*>( shape ) );
}
} // namespace

struct FeJoltWorld
{
	BroadPhaseLayers layers;
	ObjectVsBroadPhase objectVsBroadPhase;
	ObjectPairs objectPairs;
	PhysicsSystem physics;
	TempAllocator* temp = nullptr;
	JobSystem* jobs = nullptr;
	std::string state;

	~FeJoltWorld()
	{
		delete jobs;
		delete temp;
	}
};

extern "C" {

FeJoltShape* fe_jolt_shape_box( const float halfExtent[3], float convexRadius, float density )
{
	InitJolt();
	Vec3 half = ToVec3( halfExtent );
	if ( half.ReduceMin() <= 0.0f || density <= 0.0f )
	{
		return nullptr;
	}
	BoxShape* box = new BoxShape( half, std::clamp( convexRadius, 0.0f, half.ReduceMin() ) );
	box->SetDensity( density );
	return FromShape( box );
}

FeJoltShape* fe_jolt_shape_sphere( float radius, float density )
{
	InitJolt();
	if ( radius <= 0.0f || density <= 0.0f )
	{
		return nullptr;
	}
	SphereShape* sphere = new SphereShape( radius );
	sphere->SetDensity( density );
	return FromShape( sphere );
}

FeJoltShape* fe_jolt_shape_capsule( float halfHeight, float radius, float density )
{
	InitJolt();
	if ( halfHeight <= 0.0f || radius <= 0.0f || density <= 0.0f )
	{
		return nullptr;
	}
	CapsuleShape* capsule = new CapsuleShape( halfHeight, radius );
	capsule->SetDensity( density );
	return FromShape( capsule );
}

FeJoltShape* fe_jolt_shape_convex_hull( const float* points, uint32_t count, float convexRadius, float density )
{
	InitJolt();
	if ( density <= 0.0f )
	{
		return nullptr;
	}
	Array<Vec3> vertices;
	vertices.reserve( count );
	for ( uint32_t i = 0; i < count; ++i )
	{
		vertices.push_back( Vec3( points[3 * i], points[3 * i + 1], points[3 * i + 2] ) );
	}
	ConvexHullShapeSettings settings( vertices, std::max( convexRadius, 0.0f ) );
	settings.mDensity = density;
	ShapeSettings::ShapeResult result = settings.Create();
	// Jolt builds a hull from flat input too; a hull with no volume has no mass and is refused.
	if ( result.HasError() || result.Get()->GetVolume() <= 1.0e-9f )
	{
		return nullptr;
	}
	return FromShape( result.Get().GetPtr() );
}

FeJoltShape* fe_jolt_shape_add_ref( const FeJoltShape* shape )
{
	return FromShape( ToShape( shape ) );
}

void fe_jolt_shape_release( const FeJoltShape* shape )
{
	ToShape( shape )->Release();
}

FeJoltWorld* fe_jolt_world_create( const FeJoltWorldDesc* desc )
{
	InitJolt();
	FeJoltWorld* w = new FeJoltWorld();
	w->temp = new TempAllocatorImplWithMallocFallback( desc->tempAllocatorBytes );
	if ( desc->enqueue != nullptr && desc->maxConcurrency > 1 )
	{
		w->jobs = new HostJobSystem( desc->enqueue, desc->user, desc->maxConcurrency );
	}
	else
	{
		w->jobs = new InlineJobSystem();
	}
	w->physics.Init( desc->maxBodies, 0, desc->maxBodyPairs, desc->maxContactConstraints, w->layers, w->objectVsBroadPhase,
					 w->objectPairs );
	w->physics.SetGravity( ToVec3( desc->gravity ) );
	return w;
}

void fe_jolt_world_destroy( FeJoltWorld* w )
{
	BodyInterface& bi = w->physics.GetBodyInterfaceNoLock();
	BodyIDVector bodies;
	w->physics.GetBodies( bodies );
	if ( !bodies.empty() )
	{
		bi.RemoveBodies( bodies.data(), (int)bodies.size() );
		bi.DestroyBodies( bodies.data(), (int)bodies.size() );
	}
	delete w;
}

uint32_t fe_jolt_world_step( FeJoltWorld* w, float dt, int collisionSteps )
{
	return (uint32_t)w->physics.Update( dt, std::max( collisionSteps, 1 ), w->temp, w->jobs );
}

void fe_jolt_world_optimize( FeJoltWorld* w )
{
	w->physics.OptimizeBroadPhase();
}

void fe_jolt_world_set_gravity( FeJoltWorld* w, const float gravity[3] )
{
	w->physics.SetGravity( ToVec3( gravity ) );
}

uint32_t fe_jolt_world_body_count( const FeJoltWorld* w )
{
	return w->physics.GetNumBodies();
}

uint32_t fe_jolt_world_active_count( const FeJoltWorld* w )
{
	return w->physics.GetNumActiveBodies( EBodyType::RigidBody );
}

uint32_t fe_jolt_body_create( FeJoltWorld* w, const FeJoltBodyDesc* desc )
{
	EMotionType motion = desc->motion == FE_JOLT_DYNAMIC	 ? EMotionType::Dynamic
						 : desc->motion == FE_JOLT_KINEMATIC ? EMotionType::Kinematic
															 : EMotionType::Static;
	BodyCreationSettings settings( ToShape( desc->shape ), ToRVec3( desc->position ), ToQuat( desc->rotation ), motion,
								   motion == EMotionType::Static ? kStatic : kMoving );
	settings.mLinearVelocity = ToVec3( desc->linearVelocity );
	settings.mAngularVelocity = ToVec3( desc->angularVelocity );
	settings.mFriction = desc->friction;
	settings.mRestitution = desc->restitution;
	settings.mLinearDamping = desc->linearDamping;
	settings.mAngularDamping = desc->angularDamping;
	settings.mGravityFactor = desc->gravityFactor;
	settings.mAllowSleeping = desc->allowSleeping != 0;
	settings.mMotionQuality = desc->continuous != 0 ? EMotionQuality::LinearCast : EMotionQuality::Discrete;
	settings.mUserData = desc->userData;
	BodyInterface& bi = w->physics.GetBodyInterfaceNoLock();
	bool activate = motion != EMotionType::Static && desc->activate != 0;
	BodyID id = bi.CreateAndAddBody( settings, activate ? EActivation::Activate : EActivation::DontActivate );
	return id.IsInvalid() ? FE_JOLT_INVALID_BODY : id.GetIndexAndSequenceNumber();
}

void fe_jolt_body_destroy( FeJoltWorld* w, uint32_t body )
{
	BodyInterface& bi = w->physics.GetBodyInterfaceNoLock();
	BodyID id( body );
	if ( bi.IsAdded( id ) )
	{
		bi.RemoveBody( id );
		bi.DestroyBody( id );
	}
}

int fe_jolt_body_state( const FeJoltWorld* w, uint32_t body, FeJoltBodyState* out )
{
	BodyLockRead lock( w->physics.GetBodyLockInterfaceNoLock(), BodyID( body ) );
	if ( !lock.Succeeded() )
	{
		return 0;
	}
	const Body& b = lock.GetBody();
	Store( b.GetPosition(), out->position );
	Quat q = b.GetRotation();
	out->rotation[0] = q.GetX();
	out->rotation[1] = q.GetY();
	out->rotation[2] = q.GetZ();
	out->rotation[3] = q.GetW();
	Store( b.GetLinearVelocity(), out->linearVelocity );
	Store( b.GetAngularVelocity(), out->angularVelocity );
	out->active = b.IsActive() ? 1 : 0;
	return 1;
}

void fe_jolt_body_set_transform( FeJoltWorld* w, uint32_t body, const double position[3], const float rotation[4] )
{
	w->physics.GetBodyInterfaceNoLock().SetPositionAndRotation( BodyID( body ), ToRVec3( position ), ToQuat( rotation ),
																EActivation::Activate );
}

void fe_jolt_body_set_velocity( FeJoltWorld* w, uint32_t body, const float linear[3], const float angular[3] )
{
	w->physics.GetBodyInterfaceNoLock().SetLinearAndAngularVelocity( BodyID( body ), ToVec3( linear ), ToVec3( angular ) );
}

void fe_jolt_body_add_impulse( FeJoltWorld* w, uint32_t body, const float impulse[3] )
{
	w->physics.GetBodyInterfaceNoLock().AddImpulse( BodyID( body ), ToVec3( impulse ) );
}

void fe_jolt_body_add_impulse_at( FeJoltWorld* w, uint32_t body, const float impulse[3], const double point[3] )
{
	w->physics.GetBodyInterfaceNoLock().AddImpulse( BodyID( body ), ToVec3( impulse ), ToRVec3( point ) );
}

void fe_jolt_body_add_force( FeJoltWorld* w, uint32_t body, const float force[3] )
{
	w->physics.GetBodyInterfaceNoLock().AddForce( BodyID( body ), ToVec3( force ) );
}

void fe_jolt_body_move_kinematic( FeJoltWorld* w, uint32_t body, const double position[3], const float rotation[4], float dt )
{
	w->physics.GetBodyInterfaceNoLock().MoveKinematic( BodyID( body ), ToRVec3( position ), ToQuat( rotation ), dt );
}

void fe_jolt_body_set_active( FeJoltWorld* w, uint32_t body, int active )
{
	BodyInterface& bi = w->physics.GetBodyInterfaceNoLock();
	if ( active )
	{
		bi.ActivateBody( BodyID( body ) );
	}
	else
	{
		bi.DeactivateBody( BodyID( body ) );
	}
}

int fe_jolt_cast_ray( const FeJoltWorld* w, const double origin[3], const float translation[3], uint32_t ignore,
					  FeJoltHit* out )
{
	*out = FeJoltHit{};
	out->body = FE_JOLT_INVALID_BODY;
	RRayCast ray{ ToRVec3( origin ), ToVec3( translation ) };
	RayCastResult result;
	IgnoreSingleBodyFilter filter{ BodyID( ignore ) };
	if ( !w->physics.GetNarrowPhaseQueryNoLock().CastRay( ray, result, {}, {}, filter ) )
	{
		return 0;
	}
	RVec3 point = ray.GetPointOnRay( result.mFraction );
	out->body = result.mBodyID.GetIndexAndSequenceNumber();
	out->fraction = result.mFraction;
	Store( point, out->point );
	BodyLockRead lock( w->physics.GetBodyLockInterfaceNoLock(), result.mBodyID );
	if ( lock.Succeeded() )
	{
		Store( lock.GetBody().GetWorldSpaceSurfaceNormal( result.mSubShapeID2, point ), out->normal );
		out->userData = lock.GetBody().GetUserData();
	}
	return 1;
}

int fe_jolt_cast_shape( const FeJoltWorld* w, const FeJoltShape* shape, const double position[3], const float rotation[4],
						const float translation[3], uint32_t ignore, FeJoltHit* out )
{
	*out = FeJoltHit{};
	out->body = FE_JOLT_INVALID_BODY;
	RVec3 base = ToRVec3( position );
	RShapeCast cast = RShapeCast::sFromWorldTransform( ToShape( shape ), Vec3::sOne(),
													   RMat44::sRotationTranslation( ToQuat( rotation ), base ), ToVec3( translation ) );
	ShapeCastSettings settings;
	settings.mReturnDeepestPoint = true;
	ClosestHitCollisionCollector<CastShapeCollector> collector;
	IgnoreSingleBodyFilter filter{ BodyID( ignore ) };
	// Results come back relative to the start, so float precision is spent near the shape.
	w->physics.GetNarrowPhaseQueryNoLock().CastShape( cast, settings, base, collector, {}, {}, filter );
	if ( !collector.HadHit() )
	{
		return 0;
	}
	const ShapeCastResult& hit = collector.mHit;
	out->body = hit.mBodyID2.GetIndexAndSequenceNumber();
	out->fraction = hit.mFraction;
	Store( base + hit.mContactPointOn2, out->point );
	Vec3 axis = hit.mPenetrationAxis;
	Store( axis.IsNearZero() ? Vec3::sZero() : -axis.Normalized(), out->normal );
	out->penetration = hit.mFraction > 0.0f ? 0.0f : std::max( hit.mPenetrationDepth, 0.0f );
	BodyLockRead lock( w->physics.GetBodyLockInterfaceNoLock(), hit.mBodyID2 );
	if ( lock.Succeeded() )
	{
		out->userData = lock.GetBody().GetUserData();
	}
	return 1;
}

uint32_t fe_jolt_overlap_shape( const FeJoltWorld* w, const FeJoltShape* shape, const double position[3],
								const float rotation[4], uint32_t ignore, uint32_t* outBodies, uint32_t capacity )
{
	const Shape* s = ToShape( shape );
	RVec3 base = ToRVec3( position );
	RMat44 com = RMat44::sRotationTranslation( ToQuat( rotation ), base ).PreTranslated( s->GetCenterOfMass() );
	CollideShapeSettings settings;
	AllHitCollisionCollector<CollideShapeCollector> collector;
	IgnoreSingleBodyFilter filter{ BodyID( ignore ) };
	w->physics.GetNarrowPhaseQueryNoLock().CollideShape( s, Vec3::sOne(), com, settings, base, collector, {}, {}, filter );
	std::vector<uint32_t> bodies;
	bodies.reserve( collector.mHits.size() );
	for ( const CollideShapeResult& hit : collector.mHits )
	{
		bodies.push_back( hit.mBodyID2.GetIndexAndSequenceNumber() );
	}
	std::sort( bodies.begin(), bodies.end() );
	bodies.erase( std::unique( bodies.begin(), bodies.end() ), bodies.end() );
	for ( size_t i = 0; i < bodies.size() && i < capacity; ++i )
	{
		outBodies[i] = bodies[i];
	}
	return (uint32_t)bodies.size();
}

size_t fe_jolt_save( FeJoltWorld* w, const uint32_t* bodies, size_t count, const uint8_t** data )
{
	// Our header names the bodies the snapshot holds, so restore can refuse it when one is gone
	// (Jolt itself would assert): magic, 1 for a scoped snapshot, the count, then the ids.
	std::vector<uint32_t> ids;
	StateRecorderImpl recorder;
	if ( bodies == nullptr )
	{
		BodyIDVector all;
		w->physics.GetBodies( all );
		for ( BodyID id : all )
		{
			ids.push_back( id.GetIndexAndSequenceNumber() );
		}
		w->physics.SaveState( recorder );
	}
	else
	{
		BodySetFilter filter( bodies, count );
		ids.assign( bodies, bodies + count );
		w->physics.SaveState( recorder, EStateRecorderState::All, &filter );
	}
	std::sort( ids.begin(), ids.end() );
	ids.erase( std::unique( ids.begin(), ids.end() ), ids.end() );
	const uint32_t header[3] = { kStateMagic, bodies == nullptr ? 0u : 1u, (uint32_t)ids.size() };
	std::string jolt = recorder.GetData();
	w->state.clear();
	w->state.append( reinterpret_cast<const char*>( header ), sizeof( header ) );
	w->state.append( reinterpret_cast<const char*>( ids.data() ), ids.size() * sizeof( uint32_t ) );
	w->state.append( jolt );
	*data = reinterpret_cast<const uint8_t*>( w->state.data() );
	return w->state.size();
}

int fe_jolt_restore( FeJoltWorld* w, const uint8_t* data, size_t size )
{
	uint32_t header[3];
	if ( size < sizeof( header ) )
	{
		return 0;
	}
	memcpy( header, data, sizeof( header ) );
	size_t idBytes = (size_t)header[2] * sizeof( uint32_t );
	if ( header[0] != kStateMagic || header[1] > 1 || size - sizeof( header ) < idBytes )
	{
		return 0;
	}
	std::vector<uint32_t> ids( header[2] );
	memcpy( ids.data(), data + sizeof( header ), idBytes );
	const BodyInterface& bi = w->physics.GetBodyInterfaceNoLock();
	for ( uint32_t id : ids )
	{
		if ( !bi.IsAdded( BodyID( id ) ) )
		{
			return 0;
		}
	}
	StateRecorderImpl recorder;
	recorder.WriteBytes( data + sizeof( header ) + idBytes, size - sizeof( header ) - idBytes );
	if ( header[1] == 0 )
	{
		return w->physics.RestoreState( recorder ) ? 1 : 0;
	}
	BodySetFilter filter( ids.data(), ids.size() );
	return w->physics.RestoreState( recorder, &filter ) ? 1 : 0;
}

void fe_jolt_run_job( void* system, void* job )
{
	HostJobSystem::Run( system, job );
}

} // extern "C"
